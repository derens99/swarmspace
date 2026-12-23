"""Offline checks for the hybrid multi-module experiment."""

import sys
import threading
import unittest
from pathlib import Path
from unittest.mock import patch

from complex_cases import COMPLEX
from hybrid import ARMS, chains, parallel_grade, schedule
from hybrid_report import incremental_calls
from run import main
from worker import normalize_request


class HybridTests(unittest.TestCase):
    def test_requires_credits_and_complex_projects(self):
        for flags in (["--complex"], ["--scale", "--spend-credits"]):
            with patch.object(sys, "argv", ["run.py", "hybrid", "lab", *flags]), patch("sys.stderr"):
                with self.assertRaises(SystemExit) as caught:
                    main()
                self.assertEqual(caught.exception.code, 2)

    def test_each_project_reverses_all_four_workflows(self):
        rows = list(schedule(COMPLEX, 2))
        self.assertEqual(len(set(rows)), 16)
        for project in COMPLEX:
            order = [label for _, name, label in rows if name == project]
            self.assertEqual(set(order[:4]), set(ARMS))
            self.assertEqual(order[:4], order[4:][::-1])

    def test_chains_cover_both_modules_with_all_dependencies(self):
        for project in COMPLEX.values():
            groups = chains(project)
            self.assertCountEqual([i.name for g in groups for i in g], [i.name for i in project.issues])
            for group in groups:
                self.assertEqual(len(group), 8)
                self.assertEqual(len({i.path for i in group}), 2)
                seen = set()
                for issue in group:
                    self.assertTrue(seen.issuperset(issue.needs))
                    seen.add(issue.name)

    def test_plain_worker_drops_only_the_context_block(self):
        source = "# Repository context (source data only)\n| def slots():\n# End repository context\n"
        prompt = source + "# Your task\nCampaign issue: merge\n"
        self.assertEqual(normalize_request(prompt), source + "\n" + normalize_request(prompt, include_source=False))

    def test_all_four_lanes_run_and_preserve_order_and_misses(self):
        barrier = threading.Barrier(4, timeout=5)
        project = COMPLEX["booking"]
        seen = []

        def grade(*args, **kwargs):
            barrier.wait()
            return {"controls": False}

        def verify(repo, base, ref, part, checks):
            barrier.wait()
            seen.extend(i.name for i in part.issues)
            return {i.name: i.name != "merge" for i in part.issues}

        with patch("hybrid.grade", grade), patch("hybrid.verify", verify):
            result, timing = parallel_grade(None, "review", Path("."), project, None)
        expected = [i.name for i in project.issues]
        self.assertCountEqual(seen, expected)
        self.assertEqual(list(result["independent"]), expected)
        self.assertFalse(result["independent"]["merge"])
        self.assertFalse(result["controls"])
        self.assertEqual(len(timing["intervals_s"]), 4)

    def test_worker_failure_is_not_hidden_by_parallelism(self):
        with patch("hybrid.grade", return_value={}), patch("hybrid.verify", side_effect=ValueError("bad base")):
            with self.assertRaisesRegex(ValueError, "bad base"):
                parallel_grade(None, "review", Path("."), COMPLEX["orders"], None)

    def test_cumulative_usage_only_subtracted_for_confirmed_links(self):
        def call(n, attempt=1):
            usage = dict(input_tokens=10*n, cached_input_tokens=7*n, output_tokens=n)
            return dict(worker=str(n), model="luna", attempt=attempt, usage=usage)

        dispatch = [dict(worker="2", confirmed=True, **{"from": "1"}),
                    dict(worker="3", confirmed=True, **{"from": "2"})]
        row = {"calls": [call(1), call(2), call(3), call(2, 2)], "passes": [{"dispatch": dispatch}]}
        net = list(incremental_calls(row))
        self.assertEqual([c["usage"] for c in net], [call(1)["usage"]]*3 + [call(2)["usage"]])
        self.assertEqual(row["calls"][2], call(3))
        dispatch[0]["confirmed"] = False
        self.assertEqual(list(incremental_calls(row))[1], call(2))
        row["calls"][2]["usage"]["output_tokens"] = 1
        with self.assertRaisesRegex(ValueError, "cumulative usage"):
            list(incremental_calls(row))
