"""Offline checks for the matched model and effort comparison."""

import sys
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

from effort import CREDITS, LUNA, POLICIES, TERRA, schedule
from effort_report import summarize
from run import main
from scale import SCALE
from trials import trial


def fixture():
    plan = list(schedule(["toolz"], 1))
    data = {
        "plan": {"plan": plan, "issues": {"toolz": ["item"]}, "policies": POLICIES,
                 "credits_per_million": CREDITS},
        "trials": [],
    }
    for r, project, policy, arm in plan:
        calls = [
            {"attempt": n, "model": model, "effort": effort,
             "usage": {"input_tokens": 1000, "cached_input_tokens": 800, "output_tokens": 100}}
            for n, (model, effort) in enumerate(POLICIES[policy], 1)
        ]
        checks = {k: {"item": True} for k in ("public", "hidden", "independent")}
        data["trials"].append(dict(
            round=r, project=project, policy=policy, arm=arm, total_s=10, grading_s=3,
            scope=True, score=dict(controls=True, **checks), calls=calls,
        ))
    return data


class EffortTests(unittest.TestCase):
    def test_requires_explicit_spending(self):
        with patch.object(sys, "argv", ["run.py", "matrix", "lab", "--scale"]), patch("sys.stderr"):
            with self.assertRaises(SystemExit) as caught:
                main()
            self.assertEqual(caught.exception.code, 2)

    def test_matched_pairs_reverse_order(self):
        plan = list(schedule(SCALE, 3))
        self.assertEqual(len(plan), 48)
        self.assertEqual(len(set(plan)), 48)
        for policy in POLICIES:
            pairs = [arm for _, _, p, arm in plan if p == policy]
            self.assertEqual(pairs[::2].count("solo"), 3)
            for a, b in zip(pairs[::2], pairs[1::2]):
                self.assertEqual({a, b}, {"solo", "swarm"})

    def test_actual_runner_switches_only_on_second_attempt(self):
        class StopAfterDispatch(Exception):
            pass

        def check(repo, work, project, runner, *args, **kwargs):
            self.assertEqual(runner(1)[-2:], [LUNA, "high"])
            self.assertEqual(runner(2)[-2:], [TERRA, "high"])
            raise StopAfterDispatch

        with tempfile.TemporaryDirectory() as tmp, patch.dict("os.environ"), patch("trials.prepare"):
            args = SimpleNamespace(mode="live", model=LUNA, effort="high")
            for arm, method in (("solo", "run_baseline"), ("swarm", "run_swarm")):
                with patch("trials." + method, side_effect=check), self.assertRaises(StopAfterDispatch):
                    trial(Path(tmp), "toolz", arm, SCALE["toolz"], Path(tmp), args, retry=POLICIES["hybrid"][1])

    def test_mixed_credits_and_grading_time(self):
        data = fixture()
        summary = summarize(data)
        row = summary["hybrid", "swarm"]
        self.assertAlmostEqual(row["credits"], (500 + 200 + 1250 + 5000 + 1000 + 12500) / 1e6)
        self.assertEqual(row["rate"], 6)
        self.assertEqual(row["retries"], 1)
        data["trials"][0]["score"]["independent"]["item"] = False
        self.assertIsNone(summarize(data)["luna-high", "solo"]["unit"])

    def test_no_partial_or_mispriced_comparisons(self):
        for field, value in (("model", TERRA), ("usage", None)):
            data = fixture()
            data["trials"][0]["calls"][0][field] = value
            with self.assertRaises(ValueError):
                summarize(data)
        data = fixture()
        data["trials"].pop()
        with self.assertRaises(ValueError):
            summarize(data)
