"""Offline coverage of the upstream workload and matched comparisons."""

import sys
import unittest
from unittest.mock import patch

from effort import CREDITS, LUNA, POLICIES, TERRA
from upstream import ARMS, main, schedule
from upstream_cases import PROJECTS, implementation
from upstream_report import compare, render, totals


def experiment():
    issues = [row[0] for row in PROJECTS["jinja"][-1]]
    policies = {k: POLICIES["terra-medium" if k == "solo-terra" else "hybrid"] for k in ARMS}
    plan = dict(plan=list(schedule(["jinja"], 1)), policies=policies, issues={"jinja": issues},
                credits_per_million=CREDITS)
    rows = []
    for r, name, label in plan["plan"]:
        paired = label == "paired"
        model, effort = policies[label][0]
        calls = [dict(worker=str(i), model=model, effort=effort, attempt=1,
                      usage=dict(input_tokens=1000, cached_input_tokens=800, output_tokens=100))
                 for i in range(4 if paired else 1)]
        checks = {k: dict.fromkeys(issues, True) for k in ("public", "hidden", "independent")}
        rows.append(dict(round=r, project=name, label=label, mode="live", base=PROJECTS[name][1],
                         arm="swarm" if paired else "solo", total_s=30 if paired else 60,
                         calls=calls, scope=True, score=dict(controls=True, **checks),
                         verification=dict(intervals_s=[[0, 1]] * 4),
                         groups=[issues[i:i+2] for i in range(0, 8, 2)] if paired else None))
    return dict(plan=plan, trials=rows)


class UpstreamTests(unittest.TestCase):
    def test_requires_explicit_spend(self):
        for mode in ("live", "fixed", "recover-euler"):
            with patch.object(sys, "argv", ["upstream.py", mode, "lab"]), patch("sys.stderr"):
                with self.assertRaises(SystemExit) as caught:
                    main()
                self.assertEqual(caught.exception.code, 2)

    def test_rotates_all_workflows_across_all_positions(self):
        keys = list(schedule(PROJECTS, 3))
        self.assertEqual(len(set(keys)), 27)
        for name in PROJECTS:
            order = [label for _, n, label in keys if n == name]
            for i in range(3):
                self.assertCountEqual(order[i::3], ARMS)
            cases = PROJECTS[name][-1]
            self.assertEqual(len({case[1] for case in cases}), 8)

    def test_removes_only_concrete_implementation(self):
        source = '''class Headers:
    @typing.overload
    def get(self, x: str) -> str: ...
    @decorator
    def get(self, x):
        """Header by name."""
        key = x.lower()
        return self.items[key]
'''
        self.assertEqual(implementation(source, "Headers.get"),
                         ("        key = x.lower()\n        return self.items[key]\n", " " * 8))
        with self.assertRaisesRegex(ValueError, "ambiguous"):
            implementation(source * 2, "Headers.get")

    def test_counts_only_simultaneous_speed_and_unit_cost_wins(self):
        table = render(experiment())
        self.assertIn("| jinja | solo-terra | 2.00× | -57.8% | 1/1 |", table)
        self.assertIn("| jinja | solo-luna | 2.00× | +300.0% | 0/1 |", table)

    def test_fixed_followup_is_separate_from_matched_rounds(self):
        data = experiment()
        data["plan"].update(dynamic_jobs=False, plan=list(schedule(["jinja"], 1, fixed=True)))
        data["trials"] = data["trials"][:1]
        table = render(data)
        self.assertIn("| All | paired | 8/8 |", table)
        self.assertNotIn("solo", table)

    def test_includes_failed_runs_and_retry_cost(self):
        data = experiment()
        row = data["trials"][0]
        row["calls"].append(dict(row["calls"][0], model=TERRA, attempt=2))
        row["score"]["controls"] = False
        result = totals([row], CREDITS)
        self.assertAlmostEqual(result["credits"], 0.00195 * 4 + 0.0185)
        self.assertEqual(result["seconds"], 30)
        self.assertEqual(result["fixes"], 0)
        self.assertIsNone(result["unit"])
        self.assertFalse(compare(totals(data["trials"][1:], CREDITS), result)[2])
        self.assertIn("| paired | 0/8 |", render(data))
        row["calls"][-1]["model"] = LUNA
        with self.assertRaisesRegex(ValueError, "routing"):
            render(data)

    def test_rejects_partial_misgrouped_or_unmetered_trials(self):
        for damage in (
            lambda data: data["trials"].pop(),
            lambda data: data["trials"][0]["groups"][0].reverse(),
            lambda data: data["trials"][1]["score"]["hidden"].popitem(),
            lambda data: data["trials"][2]["calls"][0].update(usage=None),
        ):
            data = experiment()
            damage(data)
            with self.assertRaises(ValueError):
                render(data)
