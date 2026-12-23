"""Offline unit checks. The benchmark CLI itself runs the real paired trials."""
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import call, mock_open, patch

import interdependent_bench as bench


class Invoices(unittest.TestCase):
    def setUp(self):
        self.line, self.total = bench.contracts(1)
        self.files = {
            "producer": bench.module("producer", "unused", self.line),
            "reducer": bench.module("reducer", self.line, self.total),
            "renderer": bench.module("renderer", self.total, "unused"),
        }

    def score(self):
        return bench.holdouts(self.files, bench.contracts(1))

    def test_pipeline_and_contract_rotation(self):
        self.assertTrue(all(self.score().values()))
        self.assertNotEqual(bench.contracts(1), bench.contracts(2))
        stale = bench.holdouts(self.files, bench.contracts(2))
        self.assertFalse(stale["producer_contract"])
        self.assertFalse(stale["reducer_contract"])

    def test_first_link_matters_even_when_renderer_matches(self):
        self.files["reducer"] = bench.module("reducer", "amount", self.total)
        checks = self.score()
        self.assertFalse(checks["line_link"])
        self.assertTrue(checks["total_link"])
        self.assertFalse(checks["mixed"])
        self.assertTrue(checks["empty"])

    def test_second_link_matters_even_with_no_rows(self):
        self.files["renderer"] = bench.module("renderer", "total", "unused")
        checks = self.score()
        self.assertTrue(checks["line_link"])
        self.assertFalse(checks["total_link"])
        self.assertFalse(checks["empty"])
        self.assertFalse(checks["refund"])

    def test_reject_extra_code_and_invalid_substitutions(self):
        for source in (self.files["producer"] + "raise AssertionError\n",
                       bench.module("producer", "unused", "bad-key")):
            self.files["producer"] = source
            with self.assertRaises(ValueError):
                self.score()

    def test_branch_must_match_verified_tip(self):
        with patch.object(bench, "git", return_value="a" * 40):
            with self.assertRaises(ValueError):
                bench.published(Path("."), {}, "b" * 40)

    def test_reducer_uses_received_field_and_forwards_own_key(self):
        prompt = io.StringIO(f"Task\nINVOICE reducer {self.total}\n")
        inbox = f"Unread task mail\n- 17 question from agent-1: use {self.line}\n"
        with patch("sys.stdin", prompt), patch("builtins.open", mock_open()) as output, \
                patch.object(bench, "mail", side_effect=[inbox, "", "18"]) as mail:
            bench.worker("messages")
        self.assertEqual(mail.call_args_list, [
            call("inbox"), call("ack", "17"), call("ask", "renderer", "use " + self.total)])
        output().write.assert_called_once_with(self.files["reducer"])

    def test_control_has_no_mail_and_breaks_both_links(self):
        for role, key in zip(bench.ROLES, [self.line, self.total, "unused"]):
            with patch("sys.stdin", io.StringIO(f"INVOICE {role} {key}\n")), \
                    patch("builtins.open", mock_open()) as output, patch.object(bench, "mail") as mail:
                bench.worker("off")
                mail.assert_not_called()
                self.files[role] = output().write.call_args.args[0]
        checks = self.score()
        self.assertEqual({k for k, v in checks.items() if v},
                         {"producer_contract", "reducer_contract"})

    def test_evidence_requires_matching_acknowledgements(self):
        events = [
            dict(kind="question", id=1, task_id="agent-1", recipient_id="agent-2"),
            dict(kind="acknowledgement", message_id=1, task_id="agent-2"),
            dict(kind="question", id=3, task_id="agent-2", recipient_id="agent-3"),
            dict(kind="acknowledgement", message_id=3, task_id="agent-3"),
        ]
        self.assertTrue(bench.coordinated(events))
        self.assertFalse(bench.coordinated(events[:-1]))
        events[-1]["message_id"] = 1
        self.assertFalse(bench.coordinated(events))

    def test_three_pairs_archive_infrastructure_failure_as_failure(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "results.json"
            args = ["bench", "--n", "3", "--output", str(path)]
            outcomes = [dict(passed=True) for _ in range(5)] + [RuntimeError("failed control")]
            with patch("sys.argv", args), patch("shutil.which", return_value="/bin/swarm"), \
                    patch.object(bench, "trial", side_effect=outcomes), patch("builtins.print"):
                self.assertEqual(bench.main(), 1)
            report = json.loads(path.read_text())
            self.assertFalse(report["passed"])
            self.assertEqual([r["mode"] for r in report["trials"]], ["messages", "off"] * 3)
            self.assertEqual(report["trials"][-1]["error"], "failed control")


if __name__ == "__main__":
    unittest.main()
