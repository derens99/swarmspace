import subprocess
import unittest
from unittest.mock import patch

from bench.protocols import coordination_pilot as pilot


class CoordinationPilotTests(unittest.TestCase):
    def test_green_gate_does_not_imply_correctness(self):
        files = {"left": {"key": "stable_code"}, "right": {"ready": True}}
        result = pilot.bench.score("prerequisite", files)
        self.assertTrue(result["left_present"] and result["right_present"])
        self.assertFalse(result["resolved_lookup"])
        files["lookup"] = {"stable_code": "ready"}
        self.assertTrue(all(pilot.bench.score("prerequisite", files).values()))

    def test_missing_cost_stays_unreported_and_spawn_cap_is_two(self):
        self.assertIsNone(pilot.bench.complete_sum([0.15, None]))
        self.assertEqual(pilot.SETTINGS["dynamic"], [*pilot.SETTINGS["notes"], "--max-spawn", "2"])
        self.assertNotIn("--max-spawn", pilot.SETTINGS["off"])
        self.assertNotIn("--max-spawn", pilot.SETTINGS["notes"])

    def test_version_probe_cannot_block_the_pilot(self):
        with patch.object(pilot.shutil, "which", return_value="/bin/example"), \
                patch.object(pilot.subprocess, "run", side_effect=subprocess.TimeoutExpired("example", 3)) as run:
            info = pilot.command_info("example")
        self.assertEqual(run.call_args.kwargs["timeout"], 3)
        self.assertIsNone(info["version"])
        self.assertIn("timed out", info["error"])

    def test_self_test(self):
        with patch.object(pilot.subprocess, "run", side_effect=AssertionError("unexpected CLI probe")):
            pilot.self_test()


if __name__ == "__main__":
    unittest.main()
