import unittest

from storefront.catalog import lookup_sku
from storefront.invoice import render_invoice
from storefront.pricing import calculate_price

LARGE_ORDER = {"items": [{"price": 6000, "qty": 2}]}
SMALL_ORDER = {"items": [{"price": 1000, "qty": 1}]}


class PricingTests(unittest.TestCase):
    def test_large_subtotal(self):
        self.assertEqual(calculate_price(LARGE_ORDER), 12000)

    def test_small_subtotal(self):
        self.assertEqual(calculate_price(SMALL_ORDER), 1000)

    def test_empty_order(self):
        self.assertEqual(calculate_price({"items": []}), 0)

    def test_invoice(self):
        self.assertEqual(render_invoice(LARGE_ORDER), "TOTAL 12000")

    def test_catalog_lookup(self):
        self.assertEqual(lookup_sku("WIDGET-A")["price"], 1500)


if __name__ == "__main__":
    unittest.main()
