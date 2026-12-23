"""Offline coverage for historical benchmark configuration boundaries."""
import argparse
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest import mock

from bench.protocols import collaboration, historical
from bench.protocols import repeat


class HistoricalBenchmarks(unittest.TestCase):
    def test_version_check_accepts_only_030_and_isolates_home(self):
        completed = subprocess.CompletedProcess([], 0, stdout="swarm 0.3.0 (abc123)\n", stderr="")
        with mock.patch.object(historical.subprocess, "run", return_value=completed) as run:
            historical.require_030("/old/swarm", "batch")
        self.assertNotEqual(run.call_args.kwargs["env"]["SWARM_HOME"], str(Path.home() / ".swarm"))
        for output in ("swarm 0.4.0\n", "swarm 0.3.0-dev\n", ""):
            completed.stdout = output
            with mock.patch.object(historical.subprocess, "run", return_value=completed):
                with self.assertRaisesRegex(SystemExit, "batch.*0.3.0"):
                    historical.require_030("/new/swarm", "batch")

    def test_retired_flags_include_equals_form_without_prefix_matches(self):
        self.assertEqual(historical.retired_flags(["--shard-queue=module", "--notes", "--hedge-stall=5",
                                                   "--notes-extra", "--train"]),
                         ["--hedge-stall", "--notes", "--shard-queue"])

    def test_repeat_checks_historical_arms_and_forwarded_flags_before_writing(self):
        with tempfile.TemporaryDirectory() as tmp:
            args = argparse.Namespace(work=str(Path(tmp) / "work"), results=str(Path(tmp) / "out"),
                                      dry_run=False, only=["fixture:land"], fixtures=None,
                                      arms=None, extra_flags=["--hedge"], arm_name=None,
                                      swarm="new-swarm", reps=1)
            with mock.patch.object(repeat, "require_030", side_effect=SystemExit("0.3.0")) as guard:
                with self.assertRaises(SystemExit):
                    repeat.run(args)
            self.assertIn("--hedge", guard.call_args.args[1])
            self.assertFalse(Path(args.work).exists())
            args.extra_flags = []
            args.only = ["fixture:batch"]
            with mock.patch.object(repeat, "require_030", side_effect=SystemExit("0.3.0")) as guard:
                with self.assertRaises(SystemExit):
                    repeat.run(args)
            self.assertIn("--batch", guard.call_args.args[1])

    def test_repeat_retained_arm_does_not_require_historical_binary(self):
        args = argparse.Namespace(work="/unused/work", results="/unused/out", dry_run=True,
                                  only=["fixture:land"], fixtures=None, arms=None,
                                  extra_flags=[], arm_name=None, swarm="current-swarm", reps=1)
        with mock.patch.object(repeat, "require_030") as guard, mock.patch.object(repeat, "one") as one:
            repeat.run(args)
        guard.assert_not_called()
        self.assertEqual(one.call_args.args[4], ["--land"])

    def test_collaboration_guards_notes_before_creating_fixture(self):
        with mock.patch.object(collaboration, "require_030", side_effect=SystemExit("0.3.0")):
            with mock.patch.object(collaboration.tempfile, "TemporaryDirectory") as directory:
                with self.assertRaises(SystemExit):
                    collaboration.run_experiment(None, "new-swarm", [], collaboration.ARMS)
                directory.assert_not_called()


if __name__ == "__main__":
    unittest.main()
