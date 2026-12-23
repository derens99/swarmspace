import contextlib
import io
import tempfile
import unittest
from pathlib import Path
from unittest import mock

import assist_live
from assist_live import (SCALE, SCALE_CASES, SCALE_SCORER, agent_stats, experiment_models,
                         fresh_repo, git, main, parse_model_spec, scale_score)


class ScaleScoringTests(unittest.TestCase):
    def test_failed_and_missing_cases_stay_in_fixed_denominator(self):
        with tempfile.TemporaryDirectory() as scratch:
            work = Path(scratch)
            repo = fresh_repo(work, "baseline", SCALE)
            arm = {"repo": str(repo), "tip": git(repo, "rev-parse", "HEAD")}
            incomplete = work / "incomplete_scorer.py"
            incomplete.write_text(SCALE_SCORER.read_text().replace("test_combined", "omitted_combined"))

            score = scale_score(arm, scorer=incomplete)

        self.assertEqual(tuple(score["correct"]), SCALE_CASES)
        self.assertEqual((score["correct_count"], score["correct_total"]), (1, 14))
        self.assertEqual((score["score_failed"], score["score_missing"]), (12, 1))
        self.assertEqual(score["score_cases"]["01"]["status"], "failed")
        self.assertEqual(score["score_cases"]["combined"]["status"], "missing")
        self.assertTrue(score["suite_passes"])

    def test_codex_subscription_usage_does_not_imply_zero_dollars(self):
        with tempfile.TemporaryDirectory() as scratch:
            run = Path(scratch)
            worker = run / "agent-1"
            worker.mkdir()
            (run / "results.tsv").write_text("agent-1\taccepted\t0\t3\t0\t0\t0\tcommit\n")
            (worker / "agent.log").write_text(
                '{"type":"turn.completed","usage":{"input_tokens":50,'
                '"cached_input_tokens":10,"output_tokens":12,"reasoning_output_tokens":3}}\n'
            )

            [row] = agent_stats(run)

        self.assertEqual(row["turns"], 1)
        self.assertIsNone(row["cost_usd"])
        self.assertEqual(row["token_usage"], {"input_tokens": 50, "cached_input_tokens": 10,
                                              "output_tokens": 12, "reasoning_output_tokens": 3})


class ModelSpecTests(unittest.TestCase):
    def test_spec_selects_provider_model_and_effort(self):
        haiku = parse_model_spec("claude:haiku")
        self.assertEqual((haiku["provider"], haiku["model"], haiku["effort"]), ("claude", "haiku", "medium"))
        self.assertEqual(haiku["slug"], "haiku-medium")
        self.assertIn("SWARM_MODEL=haiku", haiku["runner"])
        luna = parse_model_spec("codex:gpt-6-luna@high")
        self.assertEqual((luna["label"], luna["slug"], luna["effort"]), ("gpt-6-luna", "gpt-6-luna-high", "high"))
        self.assertIn("SCALE_CODEX_MODEL=gpt-6-luna", luna["runner"])
        self.assertIn("SCALE_CODEX_EFFORT=high", luna["runner"])
        self.assertTrue(luna["runner"][-1].endswith("codex_runner.py"))

    def test_same_model_different_efforts_keep_label_and_distinct_slugs(self):
        med = parse_model_spec("codex:gpt-6-luna@medium")
        high = parse_model_spec("codex:gpt-6-luna@high")
        self.assertEqual(med["label"], "gpt-6-luna")
        self.assertEqual(high["label"], "gpt-6-luna")
        self.assertEqual(med["slug"], "gpt-6-luna-medium")
        self.assertEqual(high["slug"], "gpt-6-luna-high")
        self.assertNotEqual(med["slug"], high["slug"])

    def test_codex_bin_injected_only_for_codex_provider(self):
        codex_spec = parse_model_spec("codex:gpt-6-luna@high", codex_bin="/custom/bin/codex")
        self.assertEqual(codex_spec["runner"][:2], ("env", "SCALE_CODEX_BIN=/custom/bin/codex"))
        claude_spec = parse_model_spec("claude:haiku@medium", codex_bin="/custom/bin/codex")
        self.assertFalse(any(part.startswith("SCALE_CODEX_BIN=") for part in claude_spec["runner"]))

    def test_experiment_models_uses_slug_for_uniqueness_and_arm_labels(self):
        with tempfile.TemporaryDirectory() as scratch:
            work = Path(scratch)
            fake_swarm = work / "swarm"
            fake_swarm.write_text("#!/bin/sh\n")
            seen_labels = []
            seen_runners = []

            def fake_run_arm(arm_work, label, tasks, flags, *, gate, fixture, base_flags, swarm, runner):
                seen_labels.append(label)
                seen_runners.append(runner)
                return {
                    "label": label,
                    "flags": flags,
                    "wall_s": 0.1,
                    "exit": 0,
                    "repo": str(arm_work / f"repo-{label}"),
                    "run_dir": str(arm_work / f"run-{label}"),
                    "tip": "0" * 40,
                    "summary": {},
                    "agents": [],
                    "notes": [],
                    "median_agent_s": None,
                    "median_turns": None,
                    "total_cost_usd": None,
                    "token_usage": None,
                }

            with (
                mock.patch.object(assist_live, "run_arm", side_effect=fake_run_arm),
                mock.patch.object(assist_live, "git", return_value="0" * 40),
                mock.patch.object(assist_live, "scale_score", return_value={"correct": {}, "correct_count": 0}),
            ):
                report = experiment_models(
                    work,
                    models=("codex:gpt-6-luna@medium", "codex:gpt-6-luna@high"),
                    reps=1,
                    swarm=fake_swarm,
                    codex_bin="/custom/codex",
                )

        self.assertEqual(seen_labels, ["gpt-6-luna-medium-1", "gpt-6-luna-high-1"])
        self.assertTrue(all("SCALE_CODEX_BIN=/custom/codex" in runner for runner in seen_runners))
        self.assertEqual(len(report["arms"]), 2)

        with tempfile.TemporaryDirectory() as scratch:
            with self.assertRaisesRegex(SystemExit, "two model specs share a slug"):
                experiment_models(
                    Path(scratch),
                    models=("codex:gpt-6-luna@medium", "codex:gpt-6-luna@medium"),
                )

    def test_cli_codex_flag_for_models_and_scale(self):
        with tempfile.TemporaryDirectory() as scratch:
            tmp = Path(scratch)
            work = tmp / "work"
            results = tmp / "results"
            buf = io.StringIO()
            with (
                contextlib.redirect_stdout(buf),
                contextlib.redirect_stderr(buf),
            ):
                with mock.patch.object(assist_live, "experiment_models", return_value={"arms": []}) as mocked:
                    main(["models", str(work), str(results), "--codex", "/opt/codex"])
                self.assertEqual(mocked.call_args.kwargs["codex_bin"], "/opt/codex")

                work2 = tmp / "work2"
                results2 = tmp / "results2"
                with mock.patch.object(assist_live, "experiment_scale", return_value={"arms": []}) as mocked_scale:
                    main(["scale", str(work2), str(results2), "--codex"])
                self.assertTrue(mocked_scale.call_args.kwargs["codex"])

                with self.assertRaises(SystemExit):
                    main(["trap", str(tmp / "w3"), str(tmp / "r3"), "--codex"])
                with self.assertRaises(SystemExit):
                    main(["models", str(tmp / "w4"), str(tmp / "r4"), "--offline"])

    def test_malformed_spec_names_itself(self):
        for bad in ("haiku", "openai:gpt-6-luna", "codex:", "codex:a b", "codex:m@hi gh", 'claude:x"y'):
            with self.assertRaisesRegex(ValueError, "model spec"):
                parse_model_spec(bad)
