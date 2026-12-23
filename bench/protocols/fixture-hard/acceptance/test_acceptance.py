"""Held-out checks, one class per task. Agents never see this file.

Each task's check uses orders on which the other rules contribute nothing,
so it holds whichever other tasks landed. Combined needs all six.
"""
import importlib
import unittest


def run(order):
    return importlib.import_module("shop.pricing").order_total(order)


def total(order):
    result = run(order)
    return getattr(result, "total", result)


def items(*pairs, **extra):
    return {"items": [{"price": price, "qty": qty} for price, qty in pairs], **extra}


class Base(unittest.TestCase):
    def test_subtotal(self):
        self.assertEqual(total(items((3000, 2), (500, 1))), 6500)
        self.assertEqual(total(items()), 0)


class Task1Discount(unittest.TestCase):
    def test_discount(self):
        self.assertEqual(total(items((10000, 1), discount_percent=10)), 9000)
        self.assertEqual(total(items((9999, 1), discount_percent=33)), 9999 - 3299)


class Task2Shipping(unittest.TestCase):
    def test_shipping(self):
        self.assertEqual(total(items((1000, 1))), 1500)
        self.assertEqual(total(items((4999, 1))), 5499)
        self.assertEqual(total(items((5000, 1))), 5000)
        self.assertEqual(total(items()), 0)


class Task3Tax(unittest.TestCase):
    def test_tax(self):
        self.assertEqual(total(items((10000, 1), tax_percent=10)), 11000)
        self.assertEqual(total(items((9999, 1), tax_percent=7)), 9999 + 699)


class Task4Breakdown(unittest.TestCase):
    def test_breakdown(self):
        result = run(items((6000, 1)))
        self.assertEqual(result._fields, ("subtotal", "discount", "shipping", "tax", "total"))
        self.assertEqual((result.subtotal, result.total), (6000, 6000))
        receipt = importlib.import_module("shop.report").receipt(items((6000, 1)))
        self.assertEqual(
            [line.split()[0] for line in receipt.splitlines()],
            ["SUBTOTAL", "DISCOUNT", "SHIPPING", "TAX", "TOTAL"],
        )
        self.assertEqual(receipt.splitlines()[-1], "TOTAL 6000")


class Task5Gifts(unittest.TestCase):
    def test_gifts(self):
        order = items((6000, 1))
        order["items"].append({"price": 999, "qty": 3, "gift": True})
        order["items"].append({"price": 100, "qty": 1, "gift": False})
        self.assertEqual(total(order), 6100)


class Task6Validation(unittest.TestCase):
    def test_validation(self):
        for bad in (
            items((6000, 0)),
            items((-1, 1)),
            items((6000, 1), discount_percent=101),
            items((6000, 1), tax_percent=-1),
        ):
            with self.assertRaises(ValueError):
                run(bad)
        self.assertEqual(total(items((6000, 1), discount_percent=0, tax_percent=0)), 6000)


class Combined(unittest.TestCase):
    def test_all_rules_together(self):
        order = items((2000, 2), (300, 1), discount_percent=10, tax_percent=8)
        order["items"].append({"price": 1500, "qty": 1, "gift": True})
        result = run(order)
        self.assertEqual(tuple(result), (4300, 430, 500, 349, 4719))


if __name__ == "__main__":
    unittest.main()
