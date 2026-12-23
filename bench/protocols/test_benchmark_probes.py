"""Offline capability checks against the subcommand help used by both benchmarks."""
import subprocess
import unittest
from unittest import mock

import exclusive_train_bench as train
import heavy_gate_bench as heavy


class BenchmarkProbeTests(unittest.TestCase):
    def test_gate_cache_needs_both_run_flags_and_successful_help(self):
        command = ["swarm", "run", "--help"]
        for status, output, supported in (
            (0, "--gate-cache\n  --gate-cache-dir <dir>", True),
            (0, "--gate-cache-dir <dir>", False),
            (0, "--gate-cache --gate-cache-dir-old", False),
            (1, "--gate-cache --gate-cache-dir <dir>", False),
        ):
            with self.subTest(status=status, output=output), mock.patch.object(heavy, "run") as run:
                run.return_value = subprocess.CompletedProcess(command, status, "", output)
                self.assertEqual(heavy.supports_gate_cache("swarm"), supported)
                run.assert_called_once_with(command, None, check=False, timeout=30)

    def test_train_probes_each_subcommand_with_isolated_environment(self):
        env = {"SWARM_HOME": "/unused"}
        help_text = {
            "run": "--train --fast-test <cmd> --publish-policy <policy>\n"
                   "  --protect-mode <lines|semantic|strict|identity>\n"
                   "  --no-slots --no-governor --max-builds <n> --disk-floor-gb <gb>",
            "calibrate": "swarm calibrate: calibrate a gate",
            "slots": "swarm slots: inspect slots",
        }

        def respond(command, cwd, probe_env, **kwargs):
            self.assertIs(probe_env, env)
            self.assertEqual(command, ["swarm", command[1], "--help"])
            return subprocess.CompletedProcess(command, 0, help_text[command[1]], "")

        with mock.patch.object(train, "run", side_effect=respond):
            caps = train.probe_capabilities("swarm", env)
        self.assertTrue(all(caps.values()), caps)

    def test_failed_help_and_unrelated_mentions_do_not_enable_capabilities(self):
        def respond(command, *args, **kwargs):
            if command == ["swarm", "run", "--help"]:
                text = "--train-size <n> --protect-mode <lines|strict>\nidentity protection"
                return subprocess.CompletedProcess(command, 0, text, "")
            return subprocess.CompletedProcess(command, 1, "", "try swarm slots or swarm calibrate")

        with mock.patch.object(train, "run", side_effect=respond):
            caps = train.probe_capabilities("swarm", {})
        self.assertFalse(any(caps.values()), caps)
