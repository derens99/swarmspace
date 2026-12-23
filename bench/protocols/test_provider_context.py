"""Offline checks for the scoped Boltons context experiment."""
from io import StringIO
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import provider_context as context

bench = context.bench


class ProviderContextTests(unittest.TestCase):
    def test_extracts_only_requested_code_and_referenced_small_globals(self):
        source = '''raise AssertionError("never execute the module")
BOUND = 6
UNUSED = 4
class Clock:
    @classmethod
    def shift(cls):
        """Long
        example
        omitted
        from
        excerpt."""
        return BOUND

    def other(self):
        pass
'''
        text = context.excerpts("clock.py", source, "Clock.shift")
        self.assertIn("clock.py:5 Clock.shift\n    @classmethod", text)
        self.assertIn("BOUND = 6", text)
        self.assertIn("        return BOUND", text)
        for unrelated in ("UNUSED", "example", "other", "AssertionError"):
            self.assertNotIn(unrelated, text)

    def test_missing_or_ambiguous_definition_fails_before_launch(self):
        for source in ("pass", "def f(): pass\ndef f(): pass"):
            with self.assertRaisesRegex(ValueError, "x.py.*definition of f"):
                context.excerpts("x.py", source, "f")

    def test_keeps_all_requests_and_examples_and_only_owned_sources(self):
        with tempfile.TemporaryDirectory() as tmp:
            tasks = bench.write_tasks(Path(tmp), 5, {bench.project.key(i): ":" for i in bench.IDS})
            original = [Path(t).read_text() for t in tasks]
            with patch.object(bench.run, "git", return_value=b"") as git, \
                    patch.object(context, "excerpts", side_effect=lambda path, *_: "EXCERPT " + path):
                context.prepare("source", tasks)
            self.assertEqual(git.call_count, len(bench.paths(bench.IDS)))
            for call in git.call_args_list:
                self.assertEqual(call.args[:2], ("source", "show"))
                self.assertTrue(call.args[2].startswith(bench.BASE + ":boltons/"))
            for task, body, issues in zip(tasks, original, bench.GROUPS[5], strict=True):
                text = Path(task).read_text()
                self.assertTrue(text.startswith(body))
                self.assertEqual([s[8:] for s in text.splitlines() if s.startswith("EXCERPT ")],
                                 bench.paths(issues))

    def test_only_context_trial_strips_map_and_preserves_runner_rules(self):
        task = "---\nname: part-1\n---\nwork\n# Your task\nmore"
        full = "## Repo context pack (auto-generated)\nTargets: other.py\n\n# Your task\n" + task
        with patch.dict("os.environ", SWARM_WORKER_INDEX="1"), \
                patch("sys.stdin", StringIO(full)), patch.object(bench, "invoke") as invoke:
            bench.worker(context.CELL)
            standard = invoke.call_args.args[1]
            bench.worker(context.CELL, task=context.scoped_task(full))
            cell, scoped, files = invoke.call_args.args
            self.assertEqual(standard.removesuffix(full), scoped.removesuffix(task))
            self.assertIn("No network, git, delegation", scoped)
            self.assertNotIn("other.py", scoped)
            self.assertEqual(files, bench.paths(bench.GROUPS[5][0]))
            self.assertEqual((bench.MODELS[cell], bench.effort(cell)), ("gpt-6.3-astra", "low"))
            self.assertNotIn(cell, bench.CELLS)
        with self.assertRaises(ValueError):
            context.scoped_task("unexpected instructions\n# Your task\n" + task)
