import contextlib
import io
import unittest

from textkit.cli import HELP, main
from textkit.commands import COMMANDS


class CliTests(unittest.TestCase):
    def run_cli(self, *argv):
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            status = main(list(argv))
        return status, out.getvalue()

    def test_runs_a_command(self):
        self.assertEqual(self.run_cli("upper", "hi"), (0, "HI\n"))

    def test_unknown_command_prints_help(self):
        self.assertEqual(self.run_cli("nope", "hi"), (2, HELP))

    def test_help_lists_every_command(self):
        for name in COMMANDS:
            self.assertIn(f"  {name} ", HELP)


if __name__ == "__main__":
    unittest.main()
