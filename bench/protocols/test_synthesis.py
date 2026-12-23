"""Offline regression tests for the B03 synthesis protocol. No model or Git access."""
from pathlib import Path
import runpy
import tempfile
import unittest

import synthesis as s

audit = runpy.run_path(str(s.INPUTS.with_name("audit.py")))


class SynthesisTest(unittest.TestCase):
    def test_paired_tasks_share_instructions_and_partition_the_same_diffs(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)

            def prompts(arm):
                return [Path(p).read_text() for p in s.tasks(root, arm, "diff-left", "diff-right")]

            solo, = prompts("solo")
            parser, renderer = prompts("off")
            self.assertEqual([parser, renderer], prompts("adaptive"))
            self.assertIn("depends_on: [parser]", renderer)
            self.assertNotIn("accept:", parser)
            self.assertIn("accept:", renderer)
            self.assertIn("accept:", solo)
            for token, owner, other in (("diff-left", parser, renderer), ("diff-right", renderer, parser)):
                self.assertIn(token, owner)
                self.assertIn(token, solo)
                self.assertNotIn(token, other)
            for text in (parser, renderer, solo):
                self.assertNotIn("private-B03", text)
                self.assertNotIn("test_parsed_exc_with_anchor", text)

    def test_preflight_can_read_public_scripts_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            root = folder / "1-adaptive"
            tree = root / "queue/agent-2/tree"
            allowed = s.worker_permissions(folder, root, tree, root / "scratch")
            self.assertEqual(allowed[str(root / "public.sh")], "read")
            self.assertEqual(allowed[str(tree.parent / "accept.sh")], "read")
            self.assertEqual(allowed[str(tree / ".git")], "deny")
            for private in (root, tree.parent, root / "queue", folder / "grader"):
                self.assertNotIn(str(private), allowed)

    def test_disabled_mail_and_missing_telemetry_are_distinct(self):
        summary = {"collaboration": None}
        for arm in ("solo", "off"):
            self.assertEqual(s.collaboration(summary, arm)["events"], [])
        with self.assertRaises(ValueError):
            s.collaboration(summary, "adaptive")
        with self.assertRaises(ValueError):
            s.collaboration({"collaboration": {"events": [], "event_count": 1}}, "adaptive")

    def test_held_out_scoring_requires_complete_frozen_order(self):
        rows = [dict(rep=i, arm=arm) for i, arm in audit["ORDER"]]
        audit["validate_order"](rows)
        audit["validate_order"](rows[:3], diagnostic=True)
        for incomplete in (rows[:-1], rows[::-1], rows[:-1] + [rows[0]]):
            with self.assertRaises(ValueError):
                audit["validate_order"](incomplete)

    def test_complete_fix_needs_every_check_within_both_limits(self):
        final = dict(public=True, regressions=0, misses=[])
        row = dict(stages=[final], scope=True, published=True, queue_s=360, status=0,
                   meters=[{"units": 4_000_000}])
        self.assertTrue(audit["solved"](row))
        for change in (dict(scope=False), dict(published=False), dict(queue_s=360.1), dict(status=1),
                       dict(meters=[{"units": 4_000_000}, {"units": 1}])):
            self.assertFalse(audit["solved"](row | change))
        for change in (dict(public=False), dict(misses=["one"]), dict(regressions=1)):
            self.assertFalse(audit["solved"](row | dict(stages=[final | change])))

    def test_partial_or_inconsistent_pytest_counts_fail_closed(self):
        self.assertEqual(audit["counts"]("1 failed, 1 passed in 0.1s", 2, 1), 1)
        for line in ("1 passed", "2 passed", "1 failed, 1 error"):
            with self.assertRaises(ValueError):
                audit["counts"](line, 2, 1)


if __name__ == "__main__":
    unittest.main()
