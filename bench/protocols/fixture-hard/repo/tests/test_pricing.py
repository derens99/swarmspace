import unittest

from shop.pricing import order_total
from shop.report import receipt

ORDER = {"items": [{"price": 250, "qty": 2}, {"price": 200, "qty": 1}]}


class PricingTests(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(order_total(ORDER), 700)

    def test_empty_order(self):
        self.assertEqual(order_total({"items": []}), 0)

    def test_receipt(self):
        self.assertEqual(receipt(ORDER), "TOTAL 700")


if __name__ == "__main__":
    unittest.main()
