"""Unit tests for bench/model_matrix/specs.py and preflight.py."""

from __future__ import annotations

import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import preflight
import specs


class SpecsTests(unittest.TestCase):
    def test_constants_and_presets(self) -> None:
        self.assertEqual(specs.EFFORTS, ("low", "medium", "high", "xhigh", "max"))
        self.assertEqual(specs.PROVIDERS, ("codex", "claude", "auto"))
        self.assertEqual(len(specs.PRESETS["luna"]), 3)
        self.assertEqual(len(specs.PRESETS["sol"]), 3)
        self.assertEqual(len(specs.PRESETS["terra"]), 3)
        self.assertEqual(specs.PRESETS["tera"], specs.PRESETS["terra"])
        self.assertEqual(
            specs.PRESETS["terra"],
            (
                "codex:gpt-6.1-terra@medium",
                "codex:gpt-6.1-terra@high",
                "codex:gpt-6.1-terra@xhigh",
            ),
        )
        self.assertEqual(len(specs.PRESETS["codex-matrix"]), 9)
        self.assertEqual(len(specs.PRESETS["full"]), 10)
        self.assertEqual(len(specs.PRESETS["smoke"]), 4)

    def test_parse_cell_forms_and_to_dict(self) -> None:
        c1 = specs.parse_cell("codex:gpt-6.2-sol@xhigh")
        self.assertEqual(
            c1.to_dict(),
            {
                "spec": "codex:gpt-6.2-sol@xhigh",
                "cell_id": "codex-gpt-6-2-sol-xhigh",
                "provider": "codex",
                "model": "gpt-6.2-sol",
                "effort": "xhigh",
                "family": "gpt-6.2-sol",
                "is_auto": False,
            },
        )

        c2 = specs.parse_cell("claude:haiku")
        self.assertEqual(c2.provider, "claude")
        self.assertEqual(c2.model, "haiku")
        self.assertEqual(c2.effort, "medium")
        self.assertEqual(c2.family, "haiku")
        self.assertEqual(c2.cell_id, "claude-haiku-medium")
        self.assertFalse(c2.is_auto)

        c3 = specs.parse_cell("gpt-6-luna@high")
        self.assertEqual(c3.provider, "codex")
        self.assertEqual(c3.model, "gpt-6-luna")
        self.assertEqual(c3.effort, "high")
        self.assertEqual(c3.cell_id, "codex-gpt-6-luna-high")

        c4 = specs.parse_cell("gpt-6.1-tera")
        self.assertEqual(c4.spec, "codex:gpt-6.1-terra@medium")
        self.assertEqual(c4.provider, "codex")
        self.assertEqual(c4.model, "gpt-6.1-terra")
        self.assertEqual(c4.effort, "medium")
        self.assertEqual(c4.family, "gpt-6.1-terra")
        self.assertEqual(c4.cell_id, "codex-gpt-6-1-terra-medium")

        c4_explicit = specs.parse_cell("codex:gpt-6.1-tera@xhigh")
        self.assertEqual(c4_explicit.spec, "codex:gpt-6.1-terra@xhigh")
        self.assertEqual(c4_explicit.provider, "codex")
        self.assertEqual(c4_explicit.model, "gpt-6.1-terra")
        self.assertEqual(c4_explicit.effort, "xhigh")
        self.assertEqual(c4_explicit.family, "gpt-6.1-terra")
        self.assertEqual(c4_explicit.cell_id, "codex-gpt-6-1-terra-xhigh")

        c4_terra = specs.parse_cell("gpt-6.1-terra@high")
        self.assertEqual(c4_terra.spec, "gpt-6.1-terra@high")
        self.assertEqual(c4_terra.provider, "codex")
        self.assertEqual(c4_terra.model, "gpt-6.1-terra")
        self.assertEqual(c4_terra.effort, "high")
        self.assertEqual(c4_terra.family, "gpt-6.1-terra")
        self.assertEqual(c4_terra.cell_id, "codex-gpt-6-1-terra-high")

        c5 = specs.parse_cell("auto")
        self.assertEqual(c5.provider, "auto")
        self.assertEqual(c5.model, "default")
        self.assertEqual(c5.effort, "auto")
        self.assertEqual(c5.family, "auto")
        self.assertEqual(c5.cell_id, "auto-default")
        self.assertTrue(c5.is_auto)

        c6 = specs.parse_cell("auto:custom_v1.fast")
        self.assertEqual(c6.cell_id, "auto-custom-v1-fast")
        self.assertEqual(c6.model, "custom_v1.fast")
        self.assertTrue(c6.is_auto)

    def test_parse_cell_invalid_raises_with_spec(self) -> None:
        bad_specs = [
            "",
            "   ",
            "unknown:gpt-6-luna@medium",
            "codex:gpt-6-luna@turbo",
            "codex:gpt-6-luna@auto",
            "codex:-badmodel@low",
            "codex:bad/model@low",
            "codex:auto@medium",
            "auto:",
            "auto:-bad",
            "auto:default@high",
        ]
        for bad in bad_specs:
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError) as ctx:
                    specs.parse_cell(bad)
                self.assertIn(repr(bad), str(ctx.exception))

    def test_resolve_cells_presets_and_validation(self) -> None:
        full_cells = specs.resolve_cells()
        self.assertEqual(len(full_cells), 10)
        self.assertEqual(full_cells[-1].cell_id, "auto-default")

        smoke_cells = specs.resolve_cells(preset="smoke")
        self.assertEqual(
            [c.cell_id for c in smoke_cells],
            [
                "codex-gpt-6-luna-medium",
                "codex-gpt-6-luna-high",
                "codex-gpt-6-2-sol-high",
                "auto-default",
            ],
        )

        custom = specs.resolve_cells(models=["gpt-6-luna", "claude:sonnet@high"])
        self.assertEqual([c.cell_id for c in custom], ["codex-gpt-6-luna-medium", "claude-sonnet-high"])

        terra_cells = specs.resolve_cells(preset="terra")
        tera_cells = specs.resolve_cells(preset="tera")
        self.assertEqual(terra_cells, tera_cells)
        self.assertEqual(
            [c.cell_id for c in terra_cells],
            [
                "codex-gpt-6-1-terra-medium",
                "codex-gpt-6-1-terra-high",
                "codex-gpt-6-1-terra-xhigh",
            ],
        )
        self.assertTrue(all(c.model == "gpt-6.1-terra" for c in full_cells if "ter" in c.model))

        with self.assertRaises(ValueError):
            specs.resolve_cells(preset="nonexistent")

        with self.assertRaises(ValueError):
            specs.resolve_cells(models=["codex:gpt-6-luna@medium", "gpt-6-luna"])

        with self.assertRaises(ValueError):
            specs.resolve_cells(models=["codex:gpt-6.1-tera@medium", "codex:gpt-6.1-terra@medium"])

        with self.assertRaises(ValueError):
            specs.resolve_cells(models=["auto", "auto:default"])

        with self.assertRaises(ValueError):
            specs.resolve_cells(models=[])

    def test_load_auto_policy_and_resolve_auto_target(self) -> None:
        default_policy = specs.load_auto_policy()
        self.assertEqual(default_policy, specs.DEFAULT_AUTO_POLICY)

        with tempfile.TemporaryDirectory() as tmp:
            policy_path = Path(tmp) / "policy.json"
            policy_path.write_text(
                json.dumps({"high": "codex:gpt-6.2-sol@xhigh", "planner": "claude:haiku@low"}),
                encoding="utf-8",
            )
            merged = specs.load_auto_policy(policy_path)
            self.assertEqual(merged["high"], "codex:gpt-6.2-sol@xhigh")
            self.assertEqual(merged["planner"], "claude:haiku@low")
            self.assertEqual(merged["retry"], specs.DEFAULT_AUTO_POLICY["retry"])

            cell_p, reason_p = specs.resolve_auto_target(
                merged, tier="high", role="planner", is_retry=True
            )
            self.assertEqual(cell_p.cell_id, "claude-haiku-low")
            self.assertEqual(reason_p, "planner role")

            cell_r, reason_r = specs.resolve_auto_target(
                merged, tier="low", role="worker", is_retry=True
            )
            self.assertEqual(cell_r.cell_id, "codex-gpt-6-2-sol-high")
            self.assertEqual(reason_r, "retry escalation (from low)")

            cell_t, reason_t = specs.resolve_auto_target(
                merged, tier="high", role="worker", is_retry=False
            )
            self.assertEqual(cell_t.cell_id, "codex-gpt-6-2-sol-xhigh")
            self.assertEqual(reason_t, "effort tier high")

            cell_u, reason_u = specs.resolve_auto_target(
                merged, tier="unknown", role="worker", is_retry=False
            )
            self.assertEqual(cell_u.cell_id, "codex-gpt-6-luna-medium")
            self.assertEqual(reason_u, "effort tier unknown")

            policy_path.write_text(json.dumps({"low": "auto:default"}), encoding="utf-8")
            with self.assertRaises(ValueError):
                specs.load_auto_policy(policy_path)

            policy_path.write_text(json.dumps({"": "codex:gpt-6-luna@low"}), encoding="utf-8")
            with self.assertRaises(ValueError):
                specs.load_auto_policy(policy_path)

    def test_plan_task_effort_success_and_fallback(self) -> None:
        sample_json = json.dumps(
            {
                "repo": "/tmp/repo",
                "tasks": [
                    {
                        "name": "t1",
                        "recommended_effort": "low",
                        "effort_reasons": ["single file"],
                    },
                    {
                        "name": "t2",
                        "recommended_effort": "high",
                        "effort_reasons": ["shared symbol edit"],
                    },
                ],
            }
        )
        seen_envs: list[dict[str, str]] = []

        def fake_run(cmd, env=None, capture_output=True, text=True, timeout=60):
            seen_envs.append(dict(env or {}))
            return subprocess.CompletedProcess(cmd, 0, stdout=sample_json, stderr="")

        with mock.patch("specs.subprocess.run", side_effect=fake_run):
            res = specs.plan_task_effort(
                Path("/bin/swarm"),
                Path("/tmp/repo"),
                [Path("a.md"), Path("b.md")],
                env={"PATH": "/usr/bin"},
            )
        self.assertEqual(res["tier"], "high")
        self.assertEqual(res["source"], "swarm-plan")
        self.assertEqual(len(res["tasks"]), 2)
        self.assertEqual(res["tasks"][1]["effort_reasons"], ["shared symbol edit"])
        self.assertTrue(seen_envs[0].get("SWARM_HOME"))

        with mock.patch(
            "specs.subprocess.run",
            return_value=subprocess.CompletedProcess(["swarm"], 1, stdout="", stderr="err"),
        ):
            fb1 = specs.plan_task_effort(Path("/bin/swarm"), Path("/tmp/repo"), [])
        self.assertEqual(fb1, {"tier": "medium", "tasks": [], "source": "fallback"})

        with mock.patch("specs.subprocess.run", side_effect=OSError("missing")):
            fb2 = specs.plan_task_effort(Path("/bin/swarm"), Path("/tmp/repo"), [])
        self.assertEqual(fb2, {"tier": "medium", "tasks": [], "source": "fallback"})

        with mock.patch(
            "specs.subprocess.run",
            return_value=subprocess.CompletedProcess(["swarm"], 0, stdout="not json", stderr=""),
        ):
            fb3 = specs.plan_task_effort(Path("/bin/swarm"), Path("/tmp/repo"), [])
        self.assertEqual(fb3, {"tier": "medium", "tasks": [], "source": "fallback"})


class PreflightTests(unittest.TestCase):
    def test_find_codex_cli_precedence_and_warnings(self) -> None:
        def fake_ver(cmd, env=None, capture_output=True, text=True, timeout=10):
            if cmd[0] == "/opt/homebrew/bin/codex":
                return subprocess.CompletedProcess(cmd, 0, stdout="codex-cli 0.144.3\n", stderr="")
            return subprocess.CompletedProcess(cmd, 0, stdout="codex-cli 0.178.0\n", stderr="")

        with mock.patch("preflight.subprocess.run", side_effect=fake_ver):
            cli, warns = preflight.find_codex_cli(explicit="/custom/codex")
            self.assertEqual(cli, "/custom/codex")
            self.assertEqual(warns, [])

            with mock.patch.dict(os.environ, {"CODEX_APP_RUNTIME_CLI_PATH": "/env/codex"}):
                cli2, warns2 = preflight.find_codex_cli()
                self.assertEqual(cli2, "/env/codex")
                self.assertEqual(warns2, [])

            with mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop("CODEX_APP_RUNTIME_CLI_PATH", None)
                with (
                    mock.patch("preflight._is_executable", return_value=False),
                    mock.patch("preflight.shutil.which", return_value="/opt/homebrew/bin/codex"),
                ):
                    cli3, warns3 = preflight.find_codex_cli()
                    self.assertEqual(cli3, "/opt/homebrew/bin/codex")
                    self.assertEqual(len(warns3), 1)
                    self.assertIn("0.144.3", warns3[0])

    def test_find_codex_cli_homebrew_path_warns_when_chatgpt_cli_exists(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            fake_chatgpt = Path(tmp) / "chatgpt-codex"
            fake_chatgpt.write_text("#!/bin/sh\n", encoding="utf-8")
            with (
                mock.patch("preflight.CHATGPT_CODEX_CLI", fake_chatgpt),
                mock.patch("preflight.subprocess.run", return_value=subprocess.CompletedProcess(["x"], 0, stdout="codex-cli 0.150.0\n", stderr="")),
            ):
                cli, warns = preflight.find_codex_cli(explicit="/opt/homebrew/bin/codex")
                self.assertEqual(cli, "/opt/homebrew/bin/codex")
                self.assertEqual(len(warns), 1)
                self.assertIn("0.144.3", warns[0])

    def test_required_concrete_cells_expands_and_dedups(self) -> None:
        cells = specs.resolve_cells(preset="smoke")
        policy = specs.load_auto_policy()
        concrete = preflight.required_concrete_cells(cells, policy)
        self.assertEqual(
            [c.cell_id for c in concrete],
            [
                "codex-gpt-6-luna-medium",
                "codex-gpt-6-luna-high",
                "codex-gpt-6-2-sol-high",
            ],
        )

    def test_probe_codex_cell_success_and_failure(self) -> None:
        cell = specs.parse_cell("codex:gpt-6-luna@high")
        observed: dict = {}

        def fake_run(cmd, cwd=None, input=None, capture_output=True, text=True, timeout=45):
            observed["cmd"] = cmd
            observed["cwd_exists"] = Path(cwd).is_dir()
            observed["cwd_entries"] = list(Path(cwd).iterdir())
            observed["input"] = input
            return subprocess.CompletedProcess(
                cmd,
                0,
                stdout='{"type":"turn.completed"}\n',
                stderr="",
            )

        with mock.patch("preflight.subprocess.run", side_effect=fake_run):
            res = preflight.probe_codex_cell("/usr/local/bin/codex", cell)
        self.assertTrue(res["ok"])
        self.assertEqual(res["returncode"], 0)
        self.assertEqual(res["cell_id"], "codex-gpt-6-luna-high")
        self.assertTrue(observed["cwd_exists"])
        self.assertEqual(observed["cwd_entries"], [])
        self.assertIn("OK", observed["input"])
        self.assertIn("--ignore-user-config", observed["cmd"])
        self.assertIn('model_reasoning_effort="high"', observed["cmd"])
        self.assertIn('web_search="disabled"', observed["cmd"])

        fail_stdout = json.dumps({"type": "error", "message": "model refused"}) + "\n"
        with mock.patch(
            "preflight.subprocess.run",
            return_value=subprocess.CompletedProcess(["codex"], 1, stdout=fail_stdout, stderr=""),
        ):
            bad = preflight.probe_codex_cell("/usr/local/bin/codex", cell)
        self.assertFalse(bad["ok"])
        self.assertEqual(bad["returncode"], 1)
        self.assertIn("model refused", bad["detail"])

        with mock.patch(
            "preflight.subprocess.run",
            side_effect=subprocess.TimeoutExpired(["codex"], 45),
        ):
            timed = preflight.probe_codex_cell("/usr/local/bin/codex", cell)
        self.assertFalse(timed["ok"])
        self.assertIn("timed out", timed["detail"])

    def test_check_environment_pass_and_probe_toggle(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            swarm_bin = tmp_path / "swarm"
            swarm_bin.write_text("#!/bin/sh\necho swarm 0.9.0\n", encoding="utf-8")
            swarm_bin.chmod(swarm_bin.stat().st_mode | stat.S_IXUSR)

            cells = specs.resolve_cells(models=["codex:gpt-6-luna@medium", "auto:default"])
            policy = specs.load_auto_policy()

            calls: list[list[str]] = []

            def fake_run(cmd, env=None, cwd=None, input=None, capture_output=True, text=True, timeout=45):
                calls.append(list(cmd))
                if cmd[0] == str(swarm_bin):
                    self.assertTrue((env or {}).get("SWARM_HOME"))
                    self.assertNotEqual(env["SWARM_HOME"], str(Path.home() / ".swarm"))
                    return subprocess.CompletedProcess(cmd, 0, stdout="swarm 0.9.0\n", stderr="")
                if cmd[1] == "--version":
                    return subprocess.CompletedProcess(cmd, 0, stdout="codex-cli 0.178.0\n", stderr="")
                if cmd[1:3] == ["login", "status"]:
                    return subprocess.CompletedProcess(cmd, 0, stdout="Logged in using ChatGPT\n", stderr="")
                if "exec" in cmd:
                    return subprocess.CompletedProcess(cmd, 0, stdout='{"type":"turn.completed"}\n', stderr="")
                raise AssertionError(f"unexpected command: {cmd}")

            with mock.patch("preflight.subprocess.run", side_effect=fake_run):
                report_no_probe = preflight.check_environment(
                    swarm_bin=swarm_bin,
                    codex_cli="/app/codex",
                    cells=cells,
                    auto_policy=policy,
                    probe_models=False,
                    min_disk_gb=0.0,
                    check_dir=tmp_path,
                )
            self.assertTrue(report_no_probe["ok"])
            self.assertEqual(report_no_probe["probes"], [])
            self.assertFalse(any("exec" in c for c in calls))
            self.assertTrue(report_no_probe["swarm"]["sha256"])
            self.assertEqual(len(report_no_probe["concrete_cells"]), 3)

            calls.clear()
            with mock.patch("preflight.subprocess.run", side_effect=fake_run):
                report_with_probe = preflight.check_environment(
                    swarm_bin=swarm_bin,
                    codex_cli="/app/codex",
                    cells=cells,
                    auto_policy=policy,
                    probe_models=True,
                    min_disk_gb=0.0,
                    check_dir=tmp_path,
                )
            self.assertTrue(report_with_probe["ok"])
            self.assertEqual(len(report_with_probe["probes"]), 3)
            rendered = preflight.format_preflight(report_with_probe)
            self.assertIn("PASS", rendered)
            self.assertIn("codex-gpt-6-luna-medium", rendered)

    def test_check_environment_failures(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            tmp_path = Path(tmp)
            missing_swarm = tmp_path / "missing-swarm"
            cells = specs.resolve_cells(models=["codex:gpt-6-luna@medium"])
            policy = specs.load_auto_policy()

            def fake_login_fail(cmd, env=None, cwd=None, input=None, capture_output=True, text=True, timeout=45):
                if cmd[1] == "--version":
                    return subprocess.CompletedProcess(cmd, 0, stdout="codex-cli 0.144.3\n", stderr="")
                return subprocess.CompletedProcess(cmd, 1, stdout="Not logged in\n", stderr="")

            with mock.patch("preflight.subprocess.run", side_effect=fake_login_fail):
                report = preflight.check_environment(
                    swarm_bin=missing_swarm,
                    codex_cli="/usr/local/bin/codex",
                    cells=cells,
                    auto_policy=policy,
                    min_disk_gb=1e9,
                    check_dir=tmp_path,
                )
            self.assertFalse(report["ok"])
            self.assertGreaterEqual(len(report["errors"]), 3)
            self.assertEqual(len(report["warnings"]), 1)
            rendered = preflight.format_preflight(report)
            self.assertIn("FAIL", rendered)
            self.assertIn("warnings", rendered)
            self.assertIn("errors", rendered)

            # Claude-only cells do not require Codex CLI.
            swarm_bin = tmp_path / "swarm"
            swarm_bin.write_text("#!/bin/sh\n", encoding="utf-8")
            swarm_bin.chmod(swarm_bin.stat().st_mode | stat.S_IXUSR)
            claude_cells = specs.resolve_cells(models=["claude:haiku@medium"])
            with mock.patch(
                "preflight.subprocess.run",
                return_value=subprocess.CompletedProcess([str(swarm_bin), "--version"], 0, stdout="swarm 0.9.0\n", stderr=""),
            ):
                claude_report = preflight.check_environment(
                    swarm_bin=swarm_bin,
                    codex_cli=None,
                    cells=claude_cells,
                    auto_policy=policy,
                    min_disk_gb=0.0,
                    check_dir=tmp_path,
                )
            self.assertTrue(claude_report["ok"])
            self.assertFalse(claude_report["codex"]["needed"])


if __name__ == "__main__":
    unittest.main()
