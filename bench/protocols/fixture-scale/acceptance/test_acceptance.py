"""Held-out checks for fixture-scale (12 tasks + Base + Combined).

Agents never see this file. Each task's check is designed so it holds
independently of whichever other tasks landed; Combined requires all 12.
"""
import importlib
import unittest


def calc(order, *args, **kwargs):
    return importlib.import_module("storefront.pricing").calculate_price(order, *args, **kwargs)


def total(order):
    res = calc(order)
    return getattr(res, "total", res)


def make_order(*items_spec, **extra):
    items = []
    for spec in items_spec:
        if isinstance(spec, dict):
            items.append(spec)
        else:
            price, qty = spec
            items.append({"price": price, "qty": qty})
    return {"items": items, **extra}


class Base(unittest.TestCase):
    def test_base_subtotal(self):
        self.assertEqual(total(make_order((6000, 2))), 12000)
        self.assertEqual(total(make_order()), 0)
        catalog = importlib.import_module("storefront.catalog")
        self.assertEqual(catalog.lookup_sku("WIDGET-B")["price"], 6000)


class Task01Inventory(unittest.TestCase):
    def test_inventory(self):
        inv = importlib.import_module("storefront.inventory")
        ledger = inv.StockLedger({"WIDGET-A": 5})
        self.assertEqual(ledger.available("WIDGET-A"), 5)
        self.assertTrue(ledger.reserve("WIDGET-A", 3))
        self.assertEqual(ledger.available("WIDGET-A"), 2)
        self.assertFalse(ledger.reserve("WIDGET-A", 4))
        self.assertEqual(ledger.available("WIDGET-A"), 2)
        self.assertEqual(ledger.backorder("WIDGET-A", 6), 4)
        with self.assertRaises(ValueError):
            ledger.reserve("WIDGET-A", 0)


class Task02Coupons(unittest.TestCase):
    def test_coupons(self):
        coupons = importlib.import_module("storefront.coupons")
        rule = {"code": "SAVE20", "expires_day": 100, "max_uses": 5}
        self.assertEqual(coupons.validate_coupon(" save20 ", 100, 4, rule), (True, "ok"))
        self.assertEqual(coupons.validate_coupon("NOPE", 50, 0, rule), (False, "invalid_code"))
        self.assertEqual(coupons.validate_coupon("SAVE20", 101, 0, rule), (False, "expired"))
        self.assertEqual(coupons.validate_coupon("SAVE20", 50, 5, rule), (False, "limit_reached"))


class Task03Currency(unittest.TestCase):
    def test_currency(self):
        cur = importlib.import_module("storefront.currency")
        self.assertEqual(cur.convert_cents(1000, "USD", "EUR"), 920)
        self.assertEqual(cur.convert_cents(1000, "USD", "JPY"), 1500)
        self.assertEqual(cur.format_money(1234, "USD"), "$12.34")
        self.assertEqual(cur.format_money(1234, "EUR"), "EUR 12.34")
        self.assertEqual(cur.format_money(150, "JPY"), "JPY 150")
        with self.assertRaises(ValueError):
            cur.convert_cents(100, "USD", "XYZ")


class Task04Audit(unittest.TestCase):
    def test_audit(self):
        audit = importlib.import_module("storefront.audit")
        log = audit.AuditLog()
        e1 = log.append("order:created")
        e2 = log.append("order:paid")
        self.assertEqual(e1["seq"], 1)
        self.assertEqual(e1["prev"], "0" * 64)
        self.assertEqual(e2["prev"], e1["digest"])
        self.assertTrue(log.verify())
        # Tampering with returned copy does not break internal chain
        copies = log.entries()
        copies[0]["event"] = "tampered"
        self.assertTrue(log.verify())


class Task05Warehouse(unittest.TestCase):
    def test_warehouse(self):
        wh = importlib.import_module("storefront.warehouse")
        self.assertEqual(wh.route_warehouse("02139"), ("east", 3))
        self.assertEqual(wh.route_warehouse("02139", express=True), ("east", 1))
        self.assertEqual(wh.route_warehouse("55401"), ("central", 4))
        self.assertEqual(wh.route_warehouse("94107", express=True), ("west", 3))
        with self.assertRaises(ValueError):
            wh.route_warehouse("ABC")


class Task06VolumeDiscount(unittest.TestCase):
    def test_volume_discount(self):
        # Subtotal 20000 -> after 5% = 19000 (>= 10000, no shipping)
        self.assertEqual(total(make_order((2000, 10))), 19000)
        # Subtotal 25000 -> after 10% = 22500 (>= 10000, no shipping)
        self.assertEqual(total(make_order((1000, 25))), 22500)


class Task07MemberDiscount(unittest.TestCase):
    def test_member_discount(self):
        self.assertEqual(total(make_order((12000, 1), member_tier="silver")), 11400)
        self.assertEqual(total(make_order((12000, 1), member_tier="gold")), 10800)


class Task08PromoFlat(unittest.TestCase):
    def test_promo_flat(self):
        self.assertEqual(total(make_order((15000, 1), promo_cents=2500)), 12500)
        # Clamped at 0; net == 0 has 0 shipping
        self.assertEqual(total(make_order((500, 1), promo_cents=900)), 0)


class Task09ShippingTier(unittest.TestCase):
    def test_shipping_tier(self):
        self.assertEqual(total(make_order((2000, 1))), 2500)
        self.assertEqual(total(make_order((2000, 1), weight_kg=5)), 2800)
        self.assertEqual(total(make_order((10000, 1), weight_kg=5)), 10000)
        self.assertEqual(total(make_order()), 0)


class Task10HandlingFee(unittest.TestCase):
    def test_handling_fee(self):
        order = make_order(
            {"price": 6000, "qty": 1, "fragile": True},
            {"price": 6000, "qty": 1, "fragile": True, "cold_chain": True},
        )
        # 12000 + 2*250 + 400 = 12900
        self.assertEqual(total(order), 12900)


class Task11TaxRegion(unittest.TestCase):
    def test_tax_region(self):
        self.assertEqual(total(make_order((10000, 1), tax_bps=825)), 10825)
        self.assertEqual(total(make_order((12345, 1), tax_bps=700)), 12345 + 864)


class Task12PriceBreakdown(unittest.TestCase):
    def test_price_breakdown(self):
        res = calc(make_order((6000, 2)), currency="EUR")
        self.assertEqual(
            res._fields,
            (
                "subtotal", "volume_discount", "member_discount", "promo_credit",
                "shipping", "handling", "tax", "total", "currency",
            ),
        )
        self.assertEqual((res.subtotal, res.total, res.currency), (12000, 12000, "EUR"))
        inv = importlib.import_module("storefront.invoice").render_invoice(
            make_order((6000, 2)), currency="EUR"
        )
        self.assertEqual(
            [line.split()[0] for line in inv.splitlines()],
            [
                "CURRENCY", "SUBTOTAL", "VOLUME_DISCOUNT", "MEMBER_DISCOUNT",
                "PROMO_CREDIT", "SHIPPING", "HANDLING", "TAX", "TOTAL",
            ],
        )
        self.assertEqual(inv.splitlines()[0], "CURRENCY EUR")
        self.assertEqual(inv.splitlines()[-1], "TOTAL 12000")


class Combined(unittest.TestCase):
    def test_all_twelve_compose(self):
        order = make_order(
            {"price": 500, "qty": 10, "fragile": True},
            {"price": 200, "qty": 5, "cold_chain": True},
            member_tier="gold",
            promo_cents=300,
            weight_kg=4,
            tax_bps=800,
        )
        res = calc(order, currency="EUR")
        self.assertEqual(tuple(res), (6000, 300, 570, 300, 700, 650, 494, 6674, "EUR"))


if __name__ == "__main__":
    unittest.main()
