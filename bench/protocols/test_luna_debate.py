"""Offline checks of assignment boundaries, grading and paired evidence."""
from pathlib import Path
import runpy
import tempfile
import unittest
from unittest.mock import patch

import luna_debate as lab

audit = runpy.run_path(str(lab.HERE / "audit.py"))


def panel():
    return {k: [dict(answer=f"<{k}-{i}>", meter={"returncode": 0}) for i in lab.PEERS]
            for k in ("drafts", *lab.ARMS)}


class DebateTests(unittest.TestCase):
    def test_identical_proposals_and_no_outside_reviewer(self):
        data = panel()
        self.assertEqual(lab.packet(data, "solo", 1), "")
        for n in (3, 5, 10, 20):
            cross = lab.packet(data, "cross", n)
            own = lab.packet(data, "self", n)
            for i in lab.PEERS:
                self.assertEqual(f"<drafts-{i}>" in cross, i < n)
                self.assertEqual(f"<drafts-{i}>" in own, i < n)
                self.assertEqual(f"<cross-{i}>" in cross, i < n)
                self.assertEqual(f"<self-{i}>" in own, i < n)
                if i < n:
                    other = lab.PARTNERS[i-1]
                    self.assertTrue(1 <= other < n and other != i)
                    self.assertIn(f"Engineer {i} evaluating proposal {other}:", cross)
                    self.assertIn(f"Engineer {i} evaluating proposal {i}:", own)
            self.assertNotIn("<self-", cross)
            self.assertNotIn("<cross-", own)

    def test_balanced_slot_counts_and_reverse_order(self):
        self.assertEqual(lab.assignments("r1-B06")[::-1], lab.assignments("r2-B06"))
        for arm, n in lab.assignments("r1-B06"):
            self.assertEqual(len(audit["panel_calls"](panel(), arm, n)) + 1, 2*n - 1)

    def test_missing_draft_only_excludes_affected_pairs(self):
        record = dict(panel=panel(), results=[
            dict(arm=a, n=n, call=dict(meter={"returncode": 0}, answer=None))
            for a, n in lab.assignments("r1-B03")])
        record["panel"]["drafts"][2]["answer"] = "[No response received.]"
        self.assertTrue(audit["complete"](record, 3))
        self.assertFalse(audit["complete"](record, 5))

    def test_one_missed_case_or_regression_invalidates_repair(self):
        clean = dict(public=True, failed=0, regressions=0)
        self.assertTrue(audit["solved"](clean))
        for defect in (dict(public=False), dict(failed=1), dict(regressions=1)):
            self.assertFalse(audit["solved"](clean | defect))

    def test_pairs_track_gains_and_losses_separately(self):
        good = dict(score=dict(public=True, failed=0, regressions=0))
        bad = dict(score=dict(public=True, failed=1, regressions=0))
        self.assertEqual(audit["compare"]([good, bad, good], [bad, good, good]), (1, 1, 1))

    def test_syntax_error_gets_zero_credit_but_other_collection_errors_stop_grading(self):
        with tempfile.TemporaryDirectory() as tmp:
            tree = Path(tmp)
            (tree / "boltons").mkdir()
            path = tree / "boltons/ioutils.py"
            path.write_text("if True:\npass\n")
            with patch.object(lab.project, "probe", side_effect=[2, 1, 4]):
                grade = audit["score"](tree / "bad", tree, {}, "B18")
            self.assertFalse(audit["solved"](grade))
            self.assertEqual(grade["passed"], 0)
            self.assertIsNone(grade["regressions"])
            self.assertIn("IndentationError", grade["invalid"])
            audit["validate_score"](grade, "B18")
            path.write_text("pass\n")
            def broken_probe(root, tree, scripts, kind, label):
                (root / f"{label}-{kind}.log").write_text("collection error\n")
                return 1 if kind == "B18" else 2
            with patch.object(lab.project, "probe", side_effect=broken_probe):
                with self.assertRaisesRegex(ValueError, "unexpected pytest status"):
                    audit["score"](tree / "infra", tree, {}, "B18")

    def test_export_rejects_links(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "boltons"
            pkg.mkdir()
            (pkg / "x.py").write_text("x = 1\n")
            self.assertEqual(lab.export_module(root, "boltons/x.py"), "x = 1\n")
            (pkg / "y.py").symlink_to("x.py")
            with self.assertRaises(OSError):
                lab.export_module(root, "boltons/y.py")
            pkg.rename(root / "elsewhere")
            pkg.symlink_to(root / "elsewhere")
            with self.assertRaises(OSError):
                lab.export_module(root, "boltons/x.py")

    def test_verdict_is_only_a_label(self):
        self.assertEqual(audit["verdict"]("**AMEND**. Example"), "AMEND")
        self.assertEqual(audit["verdict"]("I would reject that."), "other")


if __name__ == "__main__":
    unittest.main()
