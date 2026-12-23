"""Check the three-arm ablation's schedule, goal rules and report without running anything."""
from collections import Counter
from dataclasses import replace
import json
from pathlib import Path
import unittest

from cases import CASES, UNITS, lookup
from experiments.ablation import ARMS, PAIR, choose, compare, render, schedule, sign_test
from experiments.scripted import TURN
from goals import ALL, DRY, LIVE, problems
from meter import combine, measure
from probes import script
from worker import with_context


def row(pair, rep, arm, correct=True, units=100_000, claimed=None, seconds=10.0):
    return dict(pair=pair, rep=rep, arm=arm, correct=correct, claimed=correct if claimed is None else claimed,
                rescued=False, seconds=seconds, limit_s=360, limit_units=UNITS, units=units, calls=1)


def blocks(outcomes, **extra):
    """outcomes: one (solo, one, team) tuple of booleans per block."""
    return [row(f"G{i}", 1, arm, ok, **extra) for i, block in enumerate(outcomes) for arm, ok in zip(ARMS, block)]


class AblationTest(unittest.TestCase):
    def test_luna_archive_matches_plan_checks_and_per_call_meter(self):
        archive = Path(__file__).resolve().parents[2] / "results/2026-12-15/luna-medium"
        plan = json.loads((archive/"plan.json").read_text())
        rows = json.loads((archive/"rows.json").read_text())
        self.assertEqual(plan["order"], [[r["pair"], r["rep"], r["arm"]] for r in rows])
        self.assertEqual((plan["model"], plan["effort"]), ("gpt-6-luna", "medium"))
        retries = json.loads((archive/"retry.json").read_text())
        self.assertEqual([r["variant"] for r in retries], ["clean", "restored"])
        self.assertEqual(len({r["patch_sha256"] for r in retries}), 1)
        for r in rows + retries:
            self.assertEqual(r["base"], plan["bases"][r["repo"]])
            self.assertEqual(r["roles"], [call["role"] for call in r["usage"]])
            self.assertEqual(r["calls"], len(r["usage"]))
            for key, value in combine(r["usage"]).items():
                self.assertEqual(r[key], value)
            self.assertEqual(set(r["checks"]), {"gate", "example", "hidden"})
            self.assertEqual(r["correct"], r["scope"] and all(r["checks"].values()))

    def test_solo_pair_balances_order_and_never_decides_about_a_team(self):
        order = schedule(["W1", "W4"], 1, 42, PAIR)
        self.assertEqual([a for _, _, a in order[::2]], list(reversed([a for _, _, a in order[1::2]])))
        self.assertEqual(Counter(a for _, _, a in order[::2]), Counter(PAIR))
        rows = [row(*entry) for entry in order]
        text = render(rows, PAIR)
        self.assertIn("one against solo", text)
        self.assertNotIn("team", text)
        self.assertNotIn("Decision", text)
        with self.assertRaises(ValueError):
            render(rows[:-1], PAIR)
        with self.assertRaises(ValueError):
            render(rows)

    def test_request_and_example_reach_each_worker_once(self):
        case = LIVE["W6"]
        scoped = case.goal() + "\nProject checks\n" + " ".join(case.visible.splitlines())
        for role, message in (("solo", case.goal()), ("worker", scoped), ("repair", scoped),
                              ("worker", "Write part 1."), ("planner", scoped)):
            prompt = with_context(case, message, role)
            self.assertEqual(prompt.count(case.goal()), 1)
            self.assertEqual(prompt.count(case.visible), 1)

    def test_paired_speed_and_usage_exclude_failures_and_missing_meters(self):
        rows = blocks([(True, True, False)] * 4)
        rows[1].update(seconds=5, units=50_000)
        rows[4].update(seconds=11, units=60_000)
        rows[7].update(seconds=1, units=None)
        rows[9].update(correct=False)
        text = render(rows)
        self.assertIn("| one | 2/4 | 1 | 2 | 1 | 0.800 | 0.550 |", text)
        self.assertIn("| team | 0/4 | 0 | 0 | 0 | n/a | n/a |", text)

    def test_ties_and_zero_usage_are_not_savings(self):
        rows = blocks([(True, True, True)])
        for r in rows:
            r.update(units=0)
        self.assertIn("| one | 1/1 | 0 | 0 | 0 | 1.000 | n/a |", render(rows))

    def test_schedule_is_balanced_and_repeatable(self):
        keys = [f"G{i}" for i in range(12)]
        order = schedule(keys, 3, 7)
        self.assertEqual(order, schedule(keys, 3, 7))
        self.assertNotEqual(order, schedule(keys, 3, 8))
        self.assertEqual(Counter(order), Counter((k, r, a) for k in keys for r in (1, 2, 3) for a in ARMS))
        for position in range(3):
            self.assertEqual(Counter(arm for _, _, arm in order[position::3]), dict.fromkeys(ARMS, 12))
        for i in range(0, len(order), 3):
            self.assertEqual(len({(key, rep) for key, rep, _ in order[i:i+3]}), 1)

    def test_goals_option_picks_a_subset_and_names_mistakes(self):
        self.assertEqual(list(choose(LIVE, "W4, K1")), ["W4", "K1"])
        with self.assertRaisesRegex(ValueError, "'W9'"):
            choose(LIVE, "W1,W9")
        with self.assertRaisesRegex(ValueError, "twice"):
            choose(LIVE, "W1,W1")

    def test_goal_rules(self):
        self.assertEqual(problems(ALL), [])
        self.assertFalse(set(ALL) & set(CASES))
        self.assertEqual(len(LIVE), 12)
        self.assertEqual(Counter((goal.source, goal.category) for goal in LIVE.values()),
                         {(source, kind): 3 for source in ("swarmspace", "swift-app") for kind in ("separable", "coupled")})
        for key, goal in LIVE.items():
            self.assertEqual(len(goal.files), 2, key)
            self.assertFalse(goal.solution or goal.stumble, key)
            self.assertIn(goal.visible, goal.checks["example"], key)
            self.assertNotIn(goal.checks["hidden"], goal.goal() + goal.visible, key)
        self.assertIs(lookup("D1"), DRY["D1"])
        self.assertIs(lookup("S1"), CASES["S1"])
        self.assertEqual(script("D1", "hidden"), DRY["D1"].checks["hidden"])
        goal = DRY["D1"]
        for broken, reason in [
                (replace(goal, groups=(("left.txt",), ("left.txt",))), "twice"),
                (replace(goal, groups=(("left.txt",), ())), "two nonempty"),
                (replace(goal, groups=(("../left.txt",), ("right.txt",))), "inside the repository"),
                (replace(goal, category="feature"), "category"),
                (replace(goal, checks={"gate": "", "example": ""}), "checks must be"),
                (replace(goal, source="swarmspace"), "must not carry a solution"),
                (replace(goal, source="elsewhere", solution={}), "no pinned commit")]:
            found = problems({"X": broken})
            self.assertTrue(any(reason in text for text in found), (reason, found))

    def test_scripted_usage_is_a_valid_record(self):
        record = measure(TURN)
        self.assertTrue(record["known"])
        self.assertEqual(record["units"], 15_000)
        self.assertEqual(combine([record, record])["units"], 30_000)

    def test_sign_test(self):
        self.assertEqual(sign_test(0, 0), 1.0)
        self.assertEqual(sign_test(5, 0), 1/32)
        self.assertAlmostEqual(sign_test(8, 2), 56/1024)
        self.assertGreater(sign_test(3, 3), 0.5)

    def test_report_counts_and_decision(self):
        # Two workers alone solve five blocks; nothing goes the other way.
        rows = blocks([(False, False, True)] * 5 + [(True, True, True)] * 3)
        self.assertEqual(compare([{r["arm"]: r for r in rows[i:i+3]} for i in range(0, 24, 3)], "team", "one"),
                         (5, 0, 3))
        text = render(rows)
        self.assertIn("| team | 8/8 |", text)
        self.assertIn("| one | 3/8 |", text)
        self.assertIn("| team against one | 5 | 0 | 3 | 0.031 |", text)
        self.assertIn("**Two workers beat one at comparable spend.**", text)

    def test_more_spend_does_not_count_as_a_win(self):
        # The same five wins, bought with ten times the usage.
        rows = blocks([(False, False, True)] * 5 + [(True, True, True)] * 3)
        for r in rows:
            if r["arm"] == "team":
                r["units"] = 1_000_000
        self.assertIn("did not beat one", render(rows))

    def test_limits_and_false_claims(self):
        rows = blocks([(True, True, True)] * 2)
        rows[1].update(units=UNITS + 1)             # one worker, over the allowance
        rows[2].update(correct=False, claimed=True)  # two workers, wrong but claimed
        rows[4].update(units=None)                  # unknown usage
        text = render(rows)
        self.assertIn("| one | 0/2 | 2/2 | 0 |", text)
        self.assertIn("| team | 1/2 | 1/2 | 1 |", text)

    def test_missing_spend_cannot_win_a_comparison_at_zero_units(self):
        rows = blocks([(False, False, True)] * 5)
        for r in rows:
            if r["arm"] == "one":
                r["units"] = None
        text = render(rows)
        self.assertIn("Comparable spend cannot be established", text)
        self.assertIn("| unknown | unknown |", text)
        self.assertNotIn("Two workers beat one", text)

    def test_report_rejects_a_missing_whole_repetition(self):
        rows = blocks([(True, True, True)] * 2)
        with self.assertRaisesRegex(ValueError, "same repetitions"):
            render(rows + [row("G1", 2, arm) for arm in ARMS])

    def test_report_needs_complete_blocks(self):
        rows = blocks([(True, True, True)])
        with self.assertRaises(ValueError):
            render(rows[:2])
        with self.assertRaises(ValueError):
            render(rows + [rows[0]])
        with self.assertRaises(ValueError):
            render([])


if __name__ == "__main__":
    unittest.main()
