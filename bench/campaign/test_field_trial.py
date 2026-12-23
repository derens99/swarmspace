import csv
import io
import unittest
from pathlib import Path

from field_trial import ACTIVE, FIELDS, read_records, summarize


def sheet(*rows):
    buf = io.StringIO()
    writer = csv.DictWriter(buf, FIELDS)
    writer.writeheader()
    writer.writerows(rows)
    buf.seek(0)
    return read_records(buf)


class TrialTests(unittest.TestCase):
    def setUp(self):
        self.a = dict.fromkeys(ACTIVE, 1)
        self.a.update(participant="p1", pair="two", workflow="usual", order=1, backlog="a",
                      requested=4, verified=4, regressions=0, rejected=0, interventions=2,
                      onboarding=10, elapsed=20, model_usd=3, review=7)
        self.b = dict(self.a, workflow="swarm", order=2, backlog="b", review=1, model_usd=5)

    def test_template_and_incomplete_rows_do_not_claim_savings(self):
        with Path(__file__).with_name("field-trial.csv").open() as stream:
            self.assertEqual(read_records(stream), {})
        for rows in ((self.a,), (self.a, dict(self.b, setup=""))):
            self.assertIn("No paired developer-time conclusion", summarize(sheet(*rows)))

    def test_only_comparable_quality_gets_a_break_even_rate(self):
        report = summarize(sheet(self.b, self.a))
        self.assertIn("| 6 | 2 | yes | 20 |", report)
        for key in ("rejected", "regressions", "verified"):
            report = summarize(sheet(self.a, dict(self.b, **{key: 1})))
            self.assertIn("| 6 | 2 | no | — |", report)

    def test_rejects_duplicates_clock_errors_and_nonfinite_costs(self):
        for change in (dict(order=1), dict(workflow="usual"), dict(backlog="a"),
                       dict(elapsed=1), dict(verified=5), dict(review=-1), dict(model_usd="inf")):
            with self.subTest(change=change), self.assertRaises(ValueError):
                sheet(self.a, dict(self.b, **change))
