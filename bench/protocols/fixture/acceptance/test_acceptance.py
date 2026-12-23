"""Held-out checks, one class per task. Agents never see this file."""
import contextlib
import importlib
import io
import os
import pathlib
import re
import unittest

ROOT = pathlib.Path.cwd()


def command(name):
    return importlib.import_module("textkit.commands").COMMANDS[name]


def cli(*argv):
    out = io.StringIO()
    with contextlib.redirect_stdout(out):
        status = importlib.import_module("textkit.cli").main(list(argv))
    return status, out.getvalue()


class CommandCase(unittest.TestCase):
    name = None
    given = None
    want = None

    def test_command(self):
        if self.name is None:
            self.skipTest("base class")
        self.assertEqual(command(self.name)(self.given), self.want)
        self.assertEqual(cli(self.name, self.given), (0, self.want + "\n"))
        self.assertIn(self.name, cli("no-such-command", "x")[1])
        if os.environ.get("ACCEPT_README", "1") == "1":
            self.assertIn(f"`{self.name}`", (ROOT / "README.md").read_text())


class Task1Reverse(CommandCase):
    name, given, want = "reverse", "  ab  c ", "c ba"


class Task2Wordcount(CommandCase):
    name, given, want = "wordcount", "  a b  c ", "3"


class Task3Slug(CommandCase):
    name, given, want = "slug", "  Hello  World ", "hello-world"


class Task4Rot13(CommandCase):
    name, given, want = "rot13", " Hello,  World ", "Uryyb, Jbeyq"


class Task5Rename(unittest.TestCase):
    def test_rename(self):
        util = importlib.import_module("textkit.util")
        self.assertEqual(util.squash_whitespace("  a   b \n"), "a b")
        self.assertFalse(hasattr(util, "normalize"))
        for path in (ROOT / "textkit").rglob("*.py"):
            # The identifier, not words such as "normalized" in a docstring.
            self.assertIsNone(re.search(r"\bnormalize\b", path.read_text()), path)


class Task6Stats(unittest.TestCase):
    def test_stats(self):
        stats = importlib.import_module("textkit.stats")
        self.assertEqual(stats.char_frequency("  a  ab "), {"a": 2, " ": 1, "b": 1})


class Base(unittest.TestCase):
    def test_existing_commands(self):
        self.assertEqual(command("upper")("  a  b "), "A B")
        self.assertEqual(command("lower")("  A  B "), "a b")
        self.assertEqual(cli("upper", "hi"), (0, "HI\n"))


if __name__ == "__main__":
    unittest.main()
