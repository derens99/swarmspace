"""Offline tests for fixed-size Luna teams and independent grading."""
from pathlib import Path
import runpy
import tempfile
import unittest

import luna_width as lab

audit = runpy.run_path(str(lab.ROOT / "bench/results/2026-12-18/luna-width/audit.py"))


class ParallelWidthTests(unittest.TestCase):
    def test_same_twenty_issues_at_every_width_with_no_duplicates(self):
        self.assertEqual(set(lab.GROUPS), {1, 3, 5, 10, 20})
        for n, groups in lab.GROUPS.items():
            self.assertEqual(n, len(groups))
            self.assertTrue(all(groups))
            self.assertEqual(sorted(i for group in groups for i in group), list(range(1, 21)))
            if n < 20:
                # A worker owns every issue in its files, until forced to split at 20.
                files = [name for group in groups for name in lab.paths(group)]
                self.assertEqual(len(files), len(set(files)))
        self.assertEqual([n for r, n in lab.PLAN if r == 2],
                         [n for r, n in lab.PLAN if r == 1][::-1])

    def test_task_examples_exclude_private_checks(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            scripts = {key: "true" for key in audit["KEYS"]}
            scripts["private-B03"] = "withheld"
            prompts = lab.write_tasks(root, 20, scripts)
            self.assertEqual(len(prompts), 20)
            for i, file in enumerate(prompts, 1):
                text = Path(file).read_text()
                self.assertIn(lab.project.PUBLIC[i][1], text)
                self.assertNotIn("private-", text)
            self.assertNotIn("withheld", (root / "public.sh").read_text())

    def test_cannot_resume_a_parallel_run_as_serial(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            root = folder / "r3-n3"
            root.mkdir()
            lab.save(root / "frozen.json", {"rep": 3, "width": 3})
            with self.assertRaisesRegex(ValueError, "concurrency mismatch"):
                lab.trial(folder, None, 3, 3, jobs=1)

    def test_outcomes_are_in_assignment_order_and_unique(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / "queue").mkdir()
            file = folder / "queue/results.tsv"
            records = "# train\t1\nagent-2\taccepted\t1\nagent-1\ttests_failed\t2\n"
            file.write_text(records)
            self.assertEqual(audit["task_outcomes"](folder, 2), ["tests_failed", "accepted"])
            file.write_text(records + "agent-1\taccepted\t3\n")
            with self.assertRaisesRegex(ValueError, "agent-1"):
                audit["task_outcomes"](folder, 2)

    def test_peak_excludes_touching_sessions_and_ignores_missing_intervals(self):
        calls = [{"interval": v} for v in ((1, 4), (2, 4), (4, 6), (3, 5), None)]
        self.assertEqual(audit["overlap"](calls), (3, 1, 9))
        self.assertEqual(audit["overlap"]([{"interval": (0, 1)}, {"interval": (1, 2)}]), (1, 2, 2))
        with self.assertRaises(ValueError):
            audit["overlap"]([{"interval": (5, 5)}])

    def test_failed_worker_does_not_erase_independent_landed_fixes(self):
        grade = {k: dict(public=True, failed=0) for k in audit["KEYS"]}
        grade["B03"]["failed"] = 1
        grade["B06"]["public"] = False
        row = dict(seconds=20, status=1, regressions=0, grade=grade,
                   queue={"interrupted": False}, calls=[{"meter": None}])
        self.assertEqual(len(audit["solved"](row)), 18)
        self.assertFalse(audit["solved"](row | {"regressions": 1}))
        self.assertFalse(audit["solved"](row | {"seconds": lab.TRIAL_LIMIT + 1}))
        self.assertIsNone(audit["summary"]([row])["usd_per_fix"])

    def test_noop_is_charged_and_cost_per_zero_fixes_is_undefined(self):
        meter = dict(input=100, cached=50, output=2, reasoning=0, turns=1, units=650, known=True)
        row = dict(regressions=0, seconds=5, queue={"interrupted": False}, calls=[{"meter": meter}],
                   grade={k: dict(public=False, failed=1) for k in audit["KEYS"]})
        result = audit["summary"]([row])
        self.assertEqual(result["mean_usd"], 0.0000065)
        self.assertIsNone(result["usd_per_fix"])
        self.assertEqual(result["fixes_per_minute"], 0)

    def test_throughput_and_cost_include_an_empty_run(self):
        meter = dict(input=100, cached=50, output=2, reasoning=0, turns=1, units=650, known=True)
        empty = dict(regressions=0, seconds=5, queue={"interrupted": False}, calls=[{"meter": meter}],
                     grade={k: dict(public=False, failed=1) for k in audit["KEYS"]})
        partial = empty | dict(seconds=25, grade=empty["grade"] | {"B01": dict(public=True, failed=0)})
        result = audit["summary"]([empty, partial])
        self.assertEqual(result["usd_per_fix"], 0.000013)
        self.assertEqual(result["fixes_per_minute"], 2)
        self.assertEqual(result["consistent"], [])
        self.assertNotIn("B01", result["missed"])

    def test_pytest_error_is_not_a_wrong_answer(self):
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "log"
            log.write_text("2 failed, 3 passed in 0.7s")
            self.assertEqual(audit["counts"](log, 1), (3, 2))
            log.write_text("1 failed, 1 error in 0.7s")
            with self.assertRaises(ValueError):
                audit["counts"](log, 1)


if __name__ == "__main__":
    unittest.main()
