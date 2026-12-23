"""Worker-facing smoke checks for the acceptance-preflight experiment."""

import sys
import unittest
from pathlib import Path


# Both the direct command and .swarm/accept run from the candidate checkout.
sys.path.insert(0, str(Path.cwd()))


def total(*items, **fields):
    from storefront.pricing import calculate_price

    order = {"items": [{"price": price, "qty": qty, **flags} for price, qty, flags in items],
             **fields}
    result = calculate_price(order)
    return getattr(result, "total", result)


class Feedback(unittest.TestCase):
    def test_01(self):
        from storefront.inventory import StockLedger

        stock = StockLedger({"SAMPLE": 8})
        self.assertTrue(stock.reserve("SAMPLE", 2))
        self.assertEqual(stock.available("SAMPLE"), 6)

    def test_02(self):
        from storefront.coupons import validate_coupon

        rule = {"code": "PRICE10", "expires_day": 20, "max_uses": 3}
        self.assertEqual(validate_coupon(" price10 ", 12, 1, rule), (True, "ok"))

    def test_03(self):
        from storefront.currency import convert_cents, format_money

        self.assertEqual(convert_cents(500, "USD", "EUR"), 460)
        self.assertEqual(format_money(460, "EUR"), "EUR 4.60")

    def test_04(self):
        from storefront.audit import AuditLog

        log = AuditLog()
        first = log.append("new")
        self.assertEqual(log.append("packed")["prev"], first["digest"])
        self.assertTrue(log.verify())

    def test_05(self):
        from storefront.warehouse import route_warehouse

        self.assertEqual(route_warehouse("81234"), ("west", 5))

    def test_06(self):
        self.assertEqual(total((1800, 11, {})), 18810)

    def test_07(self):
        self.assertEqual(total((18000, 1, {}), member_tier="silver"), 17100)

    def test_08(self):
        self.assertEqual(total((14000, 1, {}), promo_cents=450), 13550)

    def test_09(self):
        self.assertEqual(total((4500, 1, {}), weight_kg=3), 5100)

    def test_10(self):
        self.assertEqual(total((11500, 1, {"fragile": True})), 11750)

    def test_11(self):
        self.assertEqual(total((16000, 1, {}), tax_bps=500), 16800)

    def test_12(self):
        from storefront.invoice import render_invoice

        order = {"items": [{"price": 16000, "qty": 1}]}
        invoice = render_invoice(order, currency="JPY")
        self.assertEqual(invoice.splitlines()[0], "CURRENCY JPY")
        self.assertEqual(invoice.splitlines()[-1], "TOTAL 16000")


if __name__ == "__main__":
    unittest.main()
