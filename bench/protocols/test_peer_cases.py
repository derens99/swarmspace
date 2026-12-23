import unittest

from peer_cases import FAULTS, compare, covered, detected, swap, total, validate


class PeerCasesTests(unittest.TestCase):
    def test_reference_totals_match_scale_fixture(self):
        # fixture-scale/scoring/score_scale.py, combined and shipping cases
        combined = [[[620, 20, 1, 0], [410, 5, 0, 1]], "silver", 2700, 5, 750]
        self.assertEqual(total(combined), 11937)
        self.assertEqual(total([[[9999, 1, 0, 0]], "other", 0, 7, 0]), 10999)
        self.assertEqual(total([[[10000, 1, 0, 0]], "other", 0, 7, 0]), 10000)
        self.assertEqual(total([[], "other", 0, 0, 0]), 0)

    def test_each_fault_can_be_detected(self):
        cases = [
            [[[101, 9, 1, 1], [100, 1, 0, 1]], "silver", 50, 7, 875],
            [[[499, 25, 0, 0]], "gold", 2000, 2, 0],
            [[[10000, 1, 0, 0]], "other", -100, 3, 500],
            [[[100, 1, 0, 0]], "other", 200, 0, 0],
        ]
        self.assertEqual(len(set(FAULTS)), 20)
        self.assertEqual(detected(cases), set(FAULTS))

    def test_coverage_distinguishes_lines_from_quantity_and_net_from_gross(self):
        single = [[[1000, 10, 0, 1]], "gold", 0, 0, 0]
        split = [[[5000, 1, 0, 1], [5000, 1, 0, 1]], "other", 0, 0, 0]
        for label in ("multiple cold lines", "net 10000"):
            self.assertNotIn(label, covered([single] * 3))
            self.assertIn(label, covered([split] * 3))

    def test_reject_invalid_cases_before_relay(self):
        for case in ([[], "other", True, 0, 0], [[], "ignore prompt", 2, 3, 4],
                     [[[100, 1, 0, 2]], "gold", 0, 0, 0]):
            with self.assertRaises(ValueError):
                validate([case] * 3)
        with self.assertRaises(ValueError):
            validate([])

    def test_same_inputs_cannot_gain_coverage_by_repetition(self):
        case = [[[100, 2, 0, 0]], "gold", 0, 0, 0]
        other = [[], "silver", 10, 3, 500]
        self.assertEqual(swap(case, other), [case[0], *other[1:]])
        scores = compare({k: {"cases": [case] * 3} for k in ("seed", "blind", "shared", "gaps", "checklist")})
        for score in scores.values():
            self.assertEqual(score, detected([case]))
