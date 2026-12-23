"""Exercise the pilot accounting without any calls to a provider."""

import json
import unittest
from pathlib import Path

from luna_report import ARMS, ISSUES, LEVELS, render, validate


def sample():
    schedule = [[level, name, arm] for level in LEVELS for name in ISSUES for arm in ARMS]
    plan = dict(model="gpt-6-luna", issues=ISSUES, attempts=1, plan=schedule, credits_per_million=[2, 1, 4],
                levels=list(LEVELS), limit=45, qualification={name: name for name in ISSUES})
    qualification = {name: dict(base=name, reference="reference", fingerprint=name) for name in ISSUES}
    trials = []
    for level, name, arm in schedule:
        count = 2 if arm == "script" else 1
        calls = [dict(attempt=1, usage=dict(input_tokens=100, cached_input_tokens=20, output_tokens=5))
                 for _ in range(count)]
        score = {k: dict.fromkeys(ISSUES[name], True) for k in ("public", "hidden", "independent")}
        trials.append(dict(project=name, effort=level, arm=arm, calls=calls, reserved=count,
                           mode="live", base=name, tree="reference",
                           scope=True, score=dict(controls=True, **score), total_s=60,
                           setup_s=3, run_s=50, grading_s=7))
    return dict(plan=plan, trials=trials, qualification=qualification, launch_limit=41,
                early_exit=dict(launches=1, usage=None))


class ReportTests(unittest.TestCase):
    def test_offline_report_matches_the_archived_tables(self):
        folder = Path(__file__).resolve().parents[1] / "results/2026-12-23/luna-pilot"
        tables = render(json.loads((folder / "results.json").read_bytes()))
        self.assertIn(tables, (folder / "README.md").read_text())

    def test_counts_blocked_launch_and_rejects_mismatched_qualification_and_timing(self):
        archive = sample()
        archive["launch_limit"] = 40
        with self.assertRaisesRegex(ValueError, "budget"):
            validate(archive)
        for field, value, error in (("base", "other", "fixture"), ("total_s", 51, "timing")):
            archive = sample()
            archive["trials"][0][field] = value
            with self.assertRaisesRegex(ValueError, error):
                validate(archive)

    def test_pooled_rates_use_all_sessions_and_total_time(self):
        archive = sample()
        archive["trials"][0]["score"]["hidden"]["chunk"] = False
        archive["trials"][1].update(scope=False, score=None)
        self.assertIn("| low | 9/12 | 8 | 360.00 | 1.50 | 0.0016 | 0.0002 |", render(archive))
        self.assertIn("| All | 57/60 | 40 | 1800.00 | 1.90 | 0.0080 |", render(archive))

    def test_missing_usage_or_unplanned_retries_cannot_be_scored(self):
        for change in (dict(attempt=2), dict(usage=None)):
            archive = sample()
            archive["trials"][0]["calls"][0].update(change)
            with self.assertRaisesRegex(ValueError, "retry or missing usage"):
                validate(archive)

    def test_missing_or_duplicate_treatments_fail_closed(self):
        archive = sample()
        archive["trials"].pop()
        with self.assertRaisesRegex(ValueError, "scheduled"):
            validate(archive)
        archive = sample()
        archive["plan"]["plan"][-1] = archive["plan"]["plan"][0]
        archive["trials"][-1] = archive["trials"][0]
        with self.assertRaisesRegex(ValueError, "scheduled"):
            validate(archive)
