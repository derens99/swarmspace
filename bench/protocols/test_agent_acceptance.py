"""Offline checks for test ownership, isolation and the mail protocol."""
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import provider_acceptance as gate
import provider_authored as authored
import provider_lab as lab
import provider_iteration as iteration


class AgentAcceptanceTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.journal = self.root / "run/communication/journal"
        self.journal.mkdir(parents=True)

    def message(self, index, source, target, kind, thread="", body=""):
        event = dict(id=index, task=f"agent-{source}", recipient=f"agent-{target}",
                     payload=dict(kind=kind, thread=str(thread), body=body))
        (self.journal / f"{index:020}.json").write_text(json.dumps(event))

    def test_first_editor_reply_per_author_is_locked(self):
        self.message(1, 5, 1, "question")
        self.message(2, 1, 2, "question")
        self.message(3, 2, 1, "reply", 2, "review")
        self.message(4, 2, 5, "reply", 1, "wrong thread")
        self.message(5, 1, 5, "reply", 1, "first test")
        self.message(6, 1, 5, "reply", 1, "replacement")
        self.assertEqual(gate.submissions(self.root, 5), {"agent-1": "first test"})
        self.assertNotIn("first test", str(authored.inventory(self.root, 5)))

    def test_agent_mode_cannot_use_prior_feedback(self):
        config = dict(mode="authored", effort="medium", issue=3, agents=5)
        lab.validate(config)
        with self.assertRaises(ValueError):
            lab.launch(self.root, (), dict(config, feedback_from="luna-old"))
        with patch.object(lab.provider_focus, "acceptance", side_effect=AssertionError), \
                patch.object(lab.provider_focus, "review_feedback", side_effect=AssertionError):
            paths = authored.tasks(self.root, 3, 5)
        self.assertEqual(len(paths), 5)
        for path in paths:
            prompt = Path(path).read_text()
            for value in authored.bench.project.PUBLIC[3]:
                self.assertIn(value, prompt)
                prompt = prompt.replace(value, "")
            self.assertNotIn("depends_on", prompt)
            self.assertNotIn("source_line_anchor", prompt)
            self.assertNotIn("anchor", prompt)
            self.assertNotIn("private-", prompt)
            self.assertNotIn("assert ", prompt.replace("assert statements", ""))
        self.assertFalse((self.root / "examples.sh").exists())

    def test_untrusted_scripts_are_restricted(self):
        valid = "from boltons.iterutils import chunked\nassert chunked([1], 1) == [[1]]"
        gate.parse(valid, ["boltons.iterutils"])
        for other in ("import os", "from os import system", "while True: pass",
                      "assert (1).__class__", "assert __import__('os')", "a.b = 'bad'"):
            with self.assertRaises(ValueError):
                gate.parse(valid + "\n" + other, ["boltons.iterutils"])
        with self.assertRaises(ValueError):
            gate.parse(valid.splitlines()[0], ["boltons.iterutils"])

    def test_missing_author_fails_gate(self):
        self.message(1, 3, 1, "question")
        self.message(2, 1, 3, "reply", 1, "one test")
        with patch.object(gate, "exercise") as exercise, patch.object(gate.sys, "path", []), \
                patch.dict(gate.os.environ, {"SWARM_ACCEPT_PREFLIGHT": "0"}):
            self.assertEqual(gate.gate(self.root, 3, []), 1)
        exercise.assert_called_once_with("agent-1", "one test", [])

    def test_reviewers_cannot_replace_the_original_tests(self):
        tests = {"agent-1": "script one", "agent-2": "script two"}
        build = iteration.next_tasks(tests, {"agent-1": "PASS", "agent-2": "FAIL AssertionError"})
        files = build(self.root, 1, 3)
        self.message(1, 3, 1, "question")
        self.message(2, 1, 3, "reply", 1, "substitute")
        self.assertEqual(gate.submissions(self.root, 3), tests)
        self.assertEqual(len(files), 3)
        for path in files:
            text = Path(path).read_text()
            self.assertIn("script two", text)
            self.assertIn("agent-2 reported FAIL", text)
            self.assertNotIn("withheld", text)
            self.assertNotIn("private-", text)
            self.assertNotIn("depends_on:", text)

    def test_iterations_bounded_and_independent_grading_cannot_extend_run(self):
        config = dict(mode="authored", issue=3, agents=3, effort="medium", repairs=3)
        lab.validate(config)
        for bad in (-1, 4, False, "2"):
            with self.assertRaises(ValueError):
                lab.validate(dict(config, repairs=bad))
        tests = {"agent-1": "a", "agent-2": "b"}
        with patch.object(authored, "dispatch", return_value={"tip": "done"}) as dispatch, \
                patch.object(gate, "submissions", return_value=tests), \
                patch.object(iteration, "candidate", return_value=(self.root, "done")), \
                patch.object(iteration, "evaluate", side_effect=[
                    {"agent-1": "FAIL", "agent-2": "PASS"}, {"agent-1": "PASS", "agent-2": "PASS"}]), \
                patch.object(lab, "measure", return_value={}), \
                patch.object(lab.provider_focus, "concurrency", return_value={}), \
                patch.object(lab, "participation", return_value={}), \
                patch.object(lab.bench, "save"), \
                patch.object(lab, "grade", return_value=dict(correct=[], suite=True, public=["B03"], private=[])) as grade:
            iteration.run(self.root, self.root, None, self.root, config)
        self.assertEqual(dispatch.call_count, 2)
        self.assertEqual(dispatch.call_args.kwargs["tip"], "done")
        grade.assert_called_once()
