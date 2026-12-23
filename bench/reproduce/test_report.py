import unittest
from report import summarize


class CoverageTests(unittest.TestCase):
    def test_errors_and_false_expectations_remain_in_denominator(self):
        rows=[dict(project='a',status='reproduced',reference=dict(status='passed')),
              dict(project='a',status='reproduced',reference=dict(status='reproduced')),
              dict(project='b',status='error'),dict(project='b',status='rejected')]
        got=summarize(rows)
        self.assertEqual(got['coverage'],0.25)
        self.assertEqual(got['reference_agreement'],0.5)
        self.assertEqual(got['projects']['b']['attempts'],2)

    def test_empty_results_do_not_imply_success(self):
        self.assertIsNone(summarize([])['coverage'])
        self.assertIsNone(summarize([dict(project='a',status='error')])['reference_agreement'])
