import unittest

from ledgerkit.money import format_amount, minor_units, parse_amount


class MoneyTest(unittest.TestCase):
    def test_parse(self):
        self.assertEqual(parse_amount("12.34"), 1234)
        self.assertEqual(parse_amount("1,000.5"), 100050)
        self.assertEqual(parse_amount("7", "JPY"), 7)

    def test_format(self):
        self.assertEqual(format_amount(1234), "12.34")
        self.assertEqual(format_amount(-5), "-0.05")
        self.assertEqual(format_amount(7, "JPY"), "7")

    def test_minor_units(self):
        self.assertEqual(minor_units("kwd"), 3)


if __name__ == "__main__":
    unittest.main()
