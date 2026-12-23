"""The fresh comparison and known retry diagnostic use disjoint cases."""

import ast
import json
import tempfile
import unittest
from pathlib import Path

from maintenance import DIAGNOSTIC, MAINTENANCE
from report import render
from trials import prompt, retry_context
from workload import probe


class MaintenanceTests(unittest.TestCase):
    def test_frozen_workload_has_disjoint_checks_and_ordered_dependencies(self):
        seen = set()
        for project in MAINTENANCE.values():
            earlier = set()
            self.assertGreater(len({i.path for i in project.issues}), 1)
            self.assertNotEqual(project.upstream, DIAGNOSTIC.upstream)
            for issue in project.issues:
                self.assertTrue(earlier.issuperset(issue.needs))
                self.assertNotIn(issue.name, earlier)
                earlier.add(issue.name)
                seen.add((project.upstream, issue.path, issue.name))
                self.assertNotEqual(issue.original, issue.broken)
                self.assertEqual(len({issue.public, issue.hidden, issue.boundary}), 3)
                command = probe(issue)
                self.assertIn(issue.public_test, command)
                self.assertNotIn(issue.public_test, probe(issue, hidden=True))
                self.assertNotIn("\n", command)
                self.assertNotIn(issue.hidden, prompt(issue))
                self.assertNotIn(issue.boundary, prompt(issue))
                if issue.path.endswith(".py"):
                    for example in (issue.public, issue.hidden, issue.boundary):
                        ast.parse(example)
                else:
                    self.assertIn("```javascript", prompt(issue))
                    self.assertIn("node --input-type=module", command)
        self.assertEqual(len(seen), 60)
        self.assertTrue(any(i.needs for p in MAINTENANCE.values() for i in p.issues))

    def test_upstream_checks_wait_for_the_repairs_they_exercise(self):
        tasks = {i.name: i for i in MAINTENANCE["underscore"].issues}
        self.assertIn("pairs", tasks["object"].needs)
        for name in ("min", "max"):
            self.assertIn("range", tasks[name].needs)

    def test_euler_retry_names_only_the_trusted_public_check(self):
        issue, = DIAGNOSTIC.issues
        self.assertIn("::test_empty_graph_raises", probe(issue))
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "euler.log").write_bytes(b"untrusted text\npublic-upstream-failed\n")
            retry = retry_context(root, [issue])
        self.assertIn(issue.public_test, retry)
        self.assertNotIn("untrusted text", retry)
        self.assertNotIn(issue.hidden, retry)
        self.assertNotIn(issue.boundary, retry)

    def test_cost_and_quality_use_all_attempts_and_preserve_missing_observations(self):
        schedule = [[r, "lib", arm] for r in (1, 2) for arm in ("solo", "script", "swarm")]
        plan = dict(model="m", effort="medium", version="v", platform="linux", qualification={"lib": "p"},
                    plan=schedule, issues={"lib": ["one"]}, independent=True, usd_per_million=[5, 1, 2])
        usage = dict(input_tokens=100, cached_input_tokens=80, output_tokens=10)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "plan.json").write_text(json.dumps(plan))
            for r, project, arm in schedule:
                work = root / f"{r}-{project}-{arm}"
                work.mkdir()
                checks = {k: {"one": True} for k in ("public", "hidden", "independent")}
                calls = [dict(usage=usage, attempt=a, denials=1) for a in (1, 2)]
                trial = dict(project=project, arm=arm, scope=True, score=dict(controls=True, **checks),
                             setup_s=1, run_s=2, grading_s=3, total_s=6, calls=calls)
                (work / "result.json").write_text(json.dumps(trial))
            sheet = root / "review.csv"
            sheet.write_text("trial,minutes,escaped_regressions,false_stops\n1-lib-swarm,1,0,1\n2-lib-swarm,,0,\n")
            report = render(root)
            self.assertIn("Recorded on linux", report)
            self.assertIn("| lib | swarm | 2/2 | 10.000 | 0.000400 | 4 |", report)
            self.assertIn("| swarm | 1/1 | 1 (10.000), 2 (10.000) | 0 | — |", report)
            with self.assertRaisesRegex(ValueError, "prices differ"):
                render(root, [10, 1, 2])
            sheet.write_text("trial,minutes,escaped_regressions,false_stops\n1-lib-swarm,,,-1\n")
            with self.assertRaisesRegex(ValueError, "false_stops"):
                render(root)
