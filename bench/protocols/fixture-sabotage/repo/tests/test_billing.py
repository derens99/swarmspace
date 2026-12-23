import unittest

from billing.calc import compute_charge

STANDARD_ORDER = {"items": [{"price": 2500, "qty": 2}]}
MULTI_ITEM_ORDER = {"items": [{"price": 3000, "qty": 1}, {"price": 2000, "qty": 1}]}


class BillingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(compute_charge(STANDARD_ORDER), 5000)

    def test_multi_item_subtotal(self):
        self.assertEqual(compute_charge(MULTI_ITEM_ORDER), 5000)

    def test_empty_order(self):
        self.assertEqual(compute_charge({"items": []}), 0)

    def test_single_item(self):
        self.assertEqual(compute_charge({"items": [{"price": 1000, "qty": 1}]}), 1000)


if __name__ == "__main__":
    unittest.main()
