import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

from cases import EFFORT, MODEL, R
from worker import is_retry_call, parse_policy_target, records, resolve_model_choice


AUTO_POLICY = {
    "planner": "codex:gpt-6-luna@medium",
    "low": "codex:gpt-6-luna@low",
    "medium": "codex:gpt-6-luna@medium",
    "high": "codex:gpt-6.2-sol@high",
    "retry": "codex:gpt-6.2-sol@high",
}


class WorkerModelResolutionTests(unittest.TestCase):
    def test_fixed_defaults_and_overrides(self):
        self.assertEqual(
            resolve_model_choice({"arm": "one"}, "worker", []),
            (MODEL, EFFORT, "fixed"),
        )
        self.assertEqual(
            resolve_model_choice({"arm": "scoped"}, "worker", [], comparison=True),
            (MODEL, "high", "fixed"),
        )
        self.assertEqual(
            resolve_model_choice(
                {"arm": "one", "model": "gpt-6.2-sol", "effort": "xhigh"},
                "worker",
                [],
            ),
            ("gpt-6.2-sol", "xhigh", "fixed"),
        )

    def test_parse_policy_target_strips_optional_provider(self):
        self.assertEqual(parse_policy_target("codex:gpt-6-luna@low"), ("gpt-6-luna", "low"))
        self.assertEqual(parse_policy_target("gpt-6.2-sol@high"), ("gpt-6.2-sol", "high"))
        self.assertEqual(parse_policy_target("claude:haiku"), ("haiku", "medium"))
        for bad in ("", ":gpt@high", "codex:@high", "codex:gpt@"):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                parse_policy_target(bad)

    def test_auto_policy_planner_tier_and_fallback(self):
        cfg = {"provider": "auto", "arm": "team", "auto_policy": AUTO_POLICY, "recommended_tier": "low"}
        self.assertEqual(
            resolve_model_choice(cfg, "planner", []),
            ("gpt-6-luna", "medium", "planner role"),
        )
        self.assertEqual(
            resolve_model_choice(cfg, "worker", [{"role": "planner", "files": []}], ["a.rs"]),
            ("gpt-6-luna", "low", "effort tier low"),
        )
        cfg_xhigh = {**cfg, "recommended_tier": "xhigh"}
        self.assertEqual(
            resolve_model_choice(cfg_xhigh, "worker", [], ["a.rs"]),
            ("gpt-6-luna", "medium", "effort tier xhigh"),
        )
        cfg_default_tier = {"arm": "one", "auto_policy": AUTO_POLICY}
        self.assertEqual(
            resolve_model_choice(cfg_default_tier, "worker", []),
            ("gpt-6-luna", "medium", "effort tier medium"),
        )

    def test_team_disjoint_workers_not_treated_as_retry(self):
        cfg = {"arm": "team", "auto_policy": AUTO_POLICY, "recommended_tier": "low"}
        previous = [
            {"role": "planner", "files": []},
            {"role": "worker", "files": [R + "dag.rs"]},
        ]
        with mock.patch.dict(os.environ, {"SWARM_WORK_PATHS": json.dumps([R + "run_results.rs"])}):
            self.assertFalse(is_retry_call(cfg, "worker", previous))
            self.assertEqual(
                resolve_model_choice(cfg, "worker", previous),
                ("gpt-6-luna", "low", "effort tier low"),
            )
        with mock.patch.dict(os.environ, {"SWARM_WORK_PATHS": json.dumps([R + "dag.rs"])}):
            self.assertTrue(is_retry_call(cfg, "worker", previous))
            self.assertEqual(
                resolve_model_choice(cfg, "worker", previous),
                ("gpt-6.2-sol", "high", "retry escalation (from low)"),
            )

    def test_one_arm_solo_correction_and_repair_escalation(self):
        one_cfg = {"arm": "one", "auto_policy": AUTO_POLICY, "recommended_tier": "medium"}
        self.assertEqual(
            resolve_model_choice(one_cfg, "worker", []),
            ("gpt-6-luna", "medium", "effort tier medium"),
        )
        self.assertEqual(
            resolve_model_choice(one_cfg, "worker", [{"role": "worker", "files": [R + "dag.rs"]}]),
            ("gpt-6.2-sol", "high", "retry escalation (from medium)"),
        )
        self.assertEqual(
            resolve_model_choice(one_cfg, "repair", []),
            ("gpt-6.2-sol", "high", "retry escalation (from medium)"),
        )

        solo_cfg = {"arm": "solo", "auto_policy": AUTO_POLICY, "recommended_tier": "low"}
        self.assertEqual(
            resolve_model_choice(solo_cfg, "solo", []),
            ("gpt-6-luna", "low", "effort tier low"),
        )
        self.assertEqual(
            resolve_model_choice(solo_cfg, "correction", [{"role": "solo", "files": [R + "dag.rs"]}]),
            ("gpt-6.2-sol", "high", "retry escalation (from low)"),
        )

    def test_auto_provider_without_policy_raises(self):
        with self.assertRaisesRegex(ValueError, "auto_policy"):
            resolve_model_choice({"provider": "auto", "arm": "one"}, "worker", [])


class WorkerCliEndToEndTests(unittest.TestCase):
    def _make_fake_cli(self, directory: Path) -> tuple[Path, Path]:
        log = directory / "cli_calls.jsonl"
        script = directory / "fake_codex.py"
        script.write_text(
            "import json, sys\n"
            f"log = {str(log)!r}\n"
            "args = sys.argv[1:]\n"
            "out = args[args.index('-o') + 1]\n"
            "with open(log, 'a') as f:\n"
            "    f.write(json.dumps(args) + '\\n')\n"
            "open(out, 'w').write('DONE\\n')\n"
            "print('{\"type\":\"turn.started\"}')\n"
            "print('{\"type\":\"turn.completed\",\"usage\":{\"input_tokens\":20,\"cached_input_tokens\":5,\"output_tokens\":4}}')\n"
        )
        wrapper = directory / "fake_codex.sh"
        wrapper.write_text(f"#!/bin/sh\nexec {shlex.quote(sys.executable)} -B {shlex.quote(str(script))} \"$@\"\n")
        wrapper.chmod(0o755)
        return wrapper, log

    def _run_worker(self, root: Path, cwd: Path, prompt: str, env_extra: dict[str, str] | None = None) -> None:
        worker_py = Path(__file__).resolve().parent / "worker.py"
        env = dict(os.environ)
        if env_extra:
            env.update(env_extra)
        proc = subprocess.run(
            [sys.executable, "-B", str(worker_py), str(root)],
            input=prompt,
            cwd=cwd,
            env=env,
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, proc.stderr)

    def test_worker_passes_resolved_model_effort_and_records_meter(self):
        with tempfile.TemporaryDirectory() as scratch:
            tmp = Path(scratch)
            cli, log = self._make_fake_cli(tmp)
            repo = tmp / "repo"
            repo.mkdir()
            root = tmp / "trial"
            (root / "calls").mkdir(parents=True)
            cfg = {
                "cli": str(cli),
                "pair": "S1",
                "arm": "team",
                "provider": "auto",
                "recommended_tier": "low",
                "auto_policy": AUTO_POLICY,
            }
            (root / "config.json").write_text(json.dumps(cfg))

            # 1. Planner call
            self._run_worker(root, repo, "You are the planner for a swarm.")
            # 2. Worker 1 on dag.rs
            self._run_worker(
                root, repo, "Write dag part.",
                {"SWARM_WORK_PATHS": json.dumps([R + "dag.rs"])},
            )
            # 3. Worker 2 on disjoint run_results.rs (must NOT escalate)
            self._run_worker(
                root, repo, "Write run_results part.",
                {"SWARM_WORK_PATHS": json.dumps([R + "run_results.rs"])},
            )
            # 4. Retry on dag.rs (MUST escalate)
            self._run_worker(
                root, repo, "Fix dag part.",
                {"SWARM_WORK_PATHS": json.dumps([R + "dag.rs"])},
            )

            cli_calls = [json.loads(line) for line in log.read_text().splitlines()]
            self.assertEqual(len(cli_calls), 4)
            chosen = [
                (args[args.index("-m") + 1], args[args.index("-c") + 1])
                for args in cli_calls
            ]
            self.assertEqual(
                chosen,
                [
                    ("gpt-6-luna", 'model_reasoning_effort="medium"'),
                    ("gpt-6-luna", 'model_reasoning_effort="low"'),
                    ("gpt-6-luna", 'model_reasoning_effort="low"'),
                    ("gpt-6.2-sol", 'model_reasoning_effort="high"'),
                ],
            )
            meters = records(root)
            self.assertEqual(
                [(m["role"], m["model"], m["effort"], m["selection_reason"], m["files"]) for m in meters],
                [
                    ("planner", "gpt-6-luna", "medium", "planner role", []),
                    ("worker", "gpt-6-luna", "low", "effort tier low", [R + "dag.rs"]),
                    ("worker", "gpt-6-luna", "low", "effort tier low", [R + "run_results.rs"]),
                    ("worker", "gpt-6.2-sol", "high", "retry escalation (from low)", [R + "dag.rs"]),
                ],
            )

    def test_worker_fixed_override_records_meter(self):
        with tempfile.TemporaryDirectory() as scratch:
            tmp = Path(scratch)
            cli, log = self._make_fake_cli(tmp)
            repo = tmp / "repo"
            repo.mkdir()
            root = tmp / "trial"
            (root / "calls").mkdir(parents=True)
            (root / "config.json").write_text(
                json.dumps({"cli": str(cli), "pair": "S1", "arm": "solo", "model": "gpt-6.2-sol", "effort": "high"})
            )
            self._run_worker(root, repo, "Implement S1.")
            self._run_worker(root, repo, "Fix S1.")
            cli_calls = [json.loads(line) for line in log.read_text().splitlines()]
            for args in cli_calls:
                self.assertEqual(args[args.index("-m") + 1], "gpt-6.2-sol")
                self.assertEqual(args[args.index("-c") + 1], 'model_reasoning_effort="high"')
            meters = records(root)
            self.assertEqual([m["role"] for m in meters], ["solo", "correction"])
            self.assertTrue(all(m["selection_reason"] == "fixed" for m in meters))
            self.assertTrue(all(m["files"] == [R + "dag.rs", R + "run_results.rs"] for m in meters))
