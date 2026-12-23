"""Offline checks for the multi-module maintenance campaign."""

import json
import unittest

from complex_cases import COMPLEX
from complex_checks import differential
from session_report import inspect_call, normalize_usage


class ComplexTests(unittest.TestCase):
    def test_fixture_graph_and_repeatable_independent_inputs(self):
        self.assertEqual([len(p.issues) for p in COMPLEX.values()], [16, 32])
        for project in COMPLEX.values():
            names = {}
            frozen = list(differential(project.issues))
            self.assertEqual(frozen, list(differential(project.issues)))
            for issue, check in zip(project.issues, frozen, strict=True):
                self.assertNotIn(issue.name, names)
                self.assertEqual(project.files[issue.path].count(issue.original), 1)
                self.assertTrue(all(names[n] != issue.path for n in issue.needs))
                self.assertIn(issue.boundary, check)
                self.assertNotEqual(issue.public, issue.hidden)
                compile(check, issue.name, "exec")
                names[issue.name] = issue.path
            self.assertEqual(sum(bool(i.needs) for i in project.issues), len(names) // 2)

    def test_ambiguous_session_cannot_confirm_reuse_or_disclose_id(self):
        start = b'{"type":"thread.started","thread_id":"private"}\n'
        call = {"worker": "agent-1", "usage": None}
        self.assertEqual(inspect_call(start, call), "private")
        self.assertIsNone(inspect_call(start * 2, call))
        self.assertNotIn("private", json.dumps(call))

    def test_resumed_turn_charges_only_verified_thread_deltas(self):
        def counts(n):
            return {"input_tokens": 3*n, "cached_input_tokens": 2*n, "output_tokens": n}
        calls = {i: {"usage": counts(i)} for i in range(1, 5)}
        dispatch = [{"worker": i, "from": i-1, "confirmed": i in (2, 3)} for i in range(1, 5)]
        for _ in range(2):
            normalize_usage(calls, dispatch)
            self.assertEqual(calls[2]["usage"], counts(1))
            self.assertEqual(calls[3]["usage"], counts(1))
            self.assertEqual(calls[3]["cumulative_usage"], counts(3))
            self.assertEqual(calls[4]["usage"], counts(4))
        calls[3]["cumulative_usage"] = counts(1)
        with self.assertRaises(ValueError):
            normalize_usage(calls, dispatch)
