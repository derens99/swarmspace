import unittest

from textkit.commands import COMMANDS
from textkit.util import normalize


class CommandTests(unittest.TestCase):
    def test_normalize(self):
        self.assertEqual(normalize("  a   b \n"), "a b")

    def test_upper(self):
        self.assertEqual(COMMANDS["upper"]("  a  b "), "A B")

    def test_lower(self):
        self.assertEqual(COMMANDS["lower"]("  A  B "), "a b")


if __name__ == "__main__":
    unittest.main()
