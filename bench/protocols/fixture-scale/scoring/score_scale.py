"""Post-run scoring cases for scale. Run one case against an exported tip."""

import hashlib
import json
import sys
import unittest
from pathlib import Path


def order(*items, **fields):
    return {"items": [{"price": price, "qty": qty, **flags} for price, qty, flags in items],
            **fields}


def total(cart):
    from storefront.pricing import calculate_price

    result = calculate_price(cart)
    return getattr(result, "total", result)


class PrivateCases(unittest.TestCase):
    def test_base(self):
        from storefront.catalog import lookup_sku

        self.assertEqual(total(order((8150, 2, {}), (6400, 3, {}))), 35500)
        self.assertEqual(total(order()), 0)
        self.assertEqual(lookup_sku("WIDGET-A")["price"], 1500)

    def test_01(self):
        from storefront.inventory import StockLedger

        ledger = StockLedger({"PAPER": 2})
        self.assertTrue(ledger.reserve("PAPER", 2))
        self.assertFalse(ledger.reserve("PAPER", 1))
        self.assertEqual(ledger.available("MISSING"), 0)
        self.assertEqual(ledger.backorder("PAPER", 3), 3)
        with self.assertRaises(ValueError):
            ledger.backorder("PAPER", -1)

    def test_02(self):
        from storefront.coupons import validate_coupon

        rule = {"code": " Spring-Wknd  ", "expires_day": 42, "max_uses": 2}
        self.assertEqual(validate_coupon("SPRING-WKND", 42, 1, rule), (True, "ok"))
        self.assertEqual(validate_coupon("SPRING-WKND", 43, 1, rule), (False, "expired"))
        self.assertEqual(validate_coupon("spring-wknd", 41, 2, rule), (False, "limit_reached"))
        self.assertEqual(validate_coupon("SPRINGWKND", 41, 1, rule), (False, "invalid_code"))

    def test_03(self):
        from storefront.currency import convert_cents, format_money

        self.assertEqual(convert_cents(371, "GBP", "JPY"), 704)
        self.assertEqual(convert_cents(321, "EUR", "GBP"), 275)
        self.assertEqual(format_money(275, "GBP"), "GBP 2.75")
        self.assertEqual(format_money(704, "JPY"), "JPY 704")
        with self.assertRaises(ValueError):
            convert_cents(10, "CHF", "GBP")

    def test_04(self):
        from storefront.audit import AuditLog

        log = AuditLog()
        first = log.append("received")
        digest = hashlib.sha256(f"1|{'0' * 64}|received".encode()).hexdigest()
        self.assertEqual(first["digest"], digest)
        second = log.append("sorted")
        self.assertEqual((second["seq"], second["prev"]), (2, digest))
        log.entries()[1]["prev"] = "changed"
        self.assertTrue(log.verify())

    def test_05(self):
        from storefront.warehouse import route_warehouse

        self.assertEqual(route_warehouse(" 39000"), ("east", 3))
        self.assertEqual(route_warehouse("40000", express=True), ("central", 2))
        self.assertEqual(route_warehouse("69999"), ("central", 4))
        self.assertEqual(route_warehouse("70000", express=True), ("west", 3))
        with self.assertRaises(ValueError):
            route_warehouse("١23")

    def test_06(self):
        self.assertEqual(total(order((2001, 9, {}))), 18009)
        self.assertEqual(total(order((1801, 8, {}), (1302, 2, {}))), 16162)
        self.assertEqual(total(order((900, 24, {}), (1733, 1, {}))), 21000)

    def test_07(self):
        self.assertEqual(total(order((14129, 1, {}), member_tier="gold")), 12717)
        self.assertEqual(total(order((14129, 1, {}), member_tier="platinum")), 14129)

    def test_08(self):
        self.assertEqual(total(order((19330, 1, {}), promo_cents="-45")), 19330)
        self.assertEqual(total(order((19330, 1, {}), promo_cents="2244")), 17086)
        self.assertEqual(total(order((19330, 1, {}), promo_cents=30017)), 0)

    def test_09(self):
        self.assertEqual(total(order((9999, 1, {}), weight_kg="7")), 10999)
        self.assertEqual(total(order((10000, 1, {}), weight_kg="7")), 10000)
        self.assertEqual(total(order((7200, 1, {}), weight_kg=1)), 7700)

    def test_10(self):
        cart = order((3100, 4, {"fragile": True, "cold_chain": True}),
                     (2900, 3, {"cold_chain": True}))
        self.assertEqual(total(cart), 21750)

    def test_11(self):
        self.assertEqual(total(order((17891, 1, {}), tax_bps="937")), 19567)
        self.assertEqual(total(order((17891, 1, {}))), 17891)

    def test_12(self):
        from storefront.invoice import render_invoice
        from storefront.pricing import calculate_price

        cart = order((12456, 1, {}))
        result = calculate_price(cart)
        self.assertIsInstance(result, tuple)
        self.assertEqual(result.currency, "USD")
        self.assertEqual(result._fields, ("subtotal", "volume_discount", "member_discount",
                                         "promo_credit", "shipping", "handling", "tax", "total",
                                         "currency"))
        self.assertEqual(render_invoice(cart, currency="GBP").splitlines(), [
            "CURRENCY GBP", "SUBTOTAL 12456", "VOLUME_DISCOUNT 0", "MEMBER_DISCOUNT 0",
            "PROMO_CREDIT 0", "SHIPPING 0", "HANDLING 0", "TAX 0", "TOTAL 12456",
        ])

    def test_combined(self):
        from storefront.invoice import render_invoice
        from storefront.pricing import calculate_price

        cart = order((620, 20, {"fragile": True}), (410, 5, {"cold_chain": True}),
                     member_tier="silver", promo_cents=2700, weight_kg=5, tax_bps=750)
        self.assertEqual(tuple(calculate_price(cart, "GBP")),
                         (14450, 1445, 650, 2700, 800, 650, 832, 11937, "GBP"))
        self.assertTrue(render_invoice(cart, currency="GBP").endswith("TOTAL 11937"))


def main():
    case = sys.argv[1]
    method = f"test_{case}"
    status = "missing"
    if method in unittest.defaultTestLoader.getTestCaseNames(PrivateCases):
        sys.path.insert(0, str(Path.cwd()))
        result = unittest.TextTestRunner(buffer=True).run(PrivateCases(method))
        if result.failures or result.errors or result.unexpectedSuccesses:
            status = "failed"
        elif result.testsRun == 1 and not (result.skipped or result.expectedFailures):
            status = "passed"
    print(json.dumps({"case": case, "status": status}))


if __name__ == "__main__":
    main()
