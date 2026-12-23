"""Offline checks for live rows, separate gates and native usage accounting."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import provider_backlog as bench
import provider_dashboard as dashboard
from provider_replay import groups
from provider_study import pending


class ProviderDashboardTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.trial = self.root / "1-sol"
        self.run = self.trial / "run"
        self.run.mkdir(parents=True)
        self.record = dict(model="gpt-6.2-sol", effort="medium", base=bench.BASE, tip="a" * 40,
                           landed=5, status=0, seconds=10)

    def row(self):
        return dashboard.row(self.trial, "sol", 1)

    def test_resume_skips_existing_work_and_never_requests_ultra(self):
        def states():
            return [(state, folder.name) for state, folder, _ in pending(
                self.root, ["sol", "sonnet-high"], (1, 2))]
        self.assertEqual(states(), [("busy", "1-sol"), ("new", "1-sonnet-high"),
                                    ("new", "2-sonnet-high"), ("new", "2-sol")])
        bench.save(self.trial / "frozen.json", self.record)
        self.assertEqual(states()[0], ("grade", "1-sol"))
        (self.trial / "submission").mkdir()
        self.assertEqual(states()[0], ("busy", "1-sol"))
        bench.save(self.trial / "results.json", self.record)
        self.assertNotIn("1-sol", [name for _, name in states()])
        self.assertFalse(any("ultra" in key for key in bench.CELLS))
        self.assertEqual([bench.AGY[k] for k in bench.CELLS if k.startswith("sonnet")],
                         ["claude-sonnet-5-5-" + e for e in ("low", "medium", "high")])

    def test_coordinator_timeout_overrides_missing_worker_time(self):
        (self.run / "results.tsv").write_text(
            "agent-2\tworker_failed\t0\t0\t0\t0\t0\t-\t-\t0\n"
            "# task_final\tagent-2\t-\t-\tstill running after 360 seconds\n")
        times = dashboard.worker_times(self.trial)
        self.assertEqual(times[1], dict(outcome="timed_out", seconds=360, gate=0))
        self.assertIsNone(times[0])

    def test_queued_running_frozen_and_graded_are_distinct(self):
        rows = dashboard.snapshot(self.root)["rows"]
        self.assertEqual(len(rows), 58)
        self.assertEqual(sum(r["state"] == "Queued" for r in rows), 57)
        event = dict(event="block_landed", agent="agent-3", summary="never expose me")
        (self.run / "events.jsonl").write_text(json.dumps(event) + '\n{"partial"')
        row = self.row()
        self.assertEqual(row["workers"][2], "Landed")
        self.assertNotIn("never expose me", str(row))
        self.assertEqual(row["state"], "Running")
        bench.save(self.trial / "frozen.json", self.record)
        self.assertEqual(self.row()["state"], "Awaiting grade")
        (self.trial / "submission").mkdir()
        (self.trial / "grade-B01.log").touch()
        self.assertEqual(self.row()["probes"], 1)
        scores = {k: True for k in dashboard.KEYS}
        scores.update({"private-" + k: True for k in dashboard.KEYS})
        scores.update(gate=False)
        (self.trial / "grade-gate.log").write_text("FAILED /tmp/sensitive/test_a.py::test_x - secret\n")
        bench.save(self.trial / "results.json", dict(self.record, checks=scores, complete=[]))
        row = self.row()
        self.assertEqual(row["state"], "Scored")
        self.assertEqual(row["correct"], [])
        self.assertEqual(row["failures"]["gate"], ["test_a.py::test_x"])
        self.assertEqual(len(row["public"]), 20)
        scores["gate"] = True
        scores["private-B02"] = False
        bench.save(self.trial / "results.json", dict(self.record, checks=scores, complete=[]))
        with self.assertRaises(ValueError):
            self.row()

    def test_codex_and_antigravity_logs_never_expose_text_or_price_partial_coverage(self):
        bench.save(self.trial / "frozen.json", self.record)
        for index in range(1, 6):
            folder = self.run / f"agent-{index}"
            folder.mkdir()
            log = folder / "agent.log"
            log.write_text('{"conversation_id":"hidden","usage":{"input_tokens":17,'
                           '"output_tokens":2,"cache_read_tokens":70}}\n')
            self.assertEqual(dashboard.worker_report(self.trial, index)["cache_read_tokens"], 70)
            log.write_text('SWARM_BENCH_USAGE {"input_tokens":1000,"output_tokens":10,'
                           '"cached_input_tokens":100,"text":"secret"}\n')
        row = self.row()
        self.assertEqual(row["tokens"]["output_tokens"], 50)
        self.assertNotIn("secret", str(row))
        self.assertGreater(row["estimate"], 0)
        log.write_text('AGY_ERROR: {"reason":"print_timeout"}')
        self.assertEqual(self.row()["workers"][-1], "Timed out")
        log.unlink()
        log.symlink_to(self.run / "agent-1/agent.log")
        self.assertEqual(self.row()["coverage"], 4)
        self.assertNotIn("estimate", self.row())
        log.unlink()
        os.mkfifo(log)
        self.assertIsNone(dashboard.worker_report(self.trial, 5))
        log.unlink()
        log.write_text('SWARM_BENCH_USAGE {"input_tokens":true,"output_tokens":12}')
        self.assertIsNone(dashboard.worker_report(self.trial, 5))

    def test_mislabeled_results_and_script_injection(self):
        bench.save(self.trial / "frozen.json", dict(self.record, effort="max"))
        with self.assertRaises(ValueError):
            self.row()
        page = dashboard.render({"text": "</script><script>alert(1)</script>"})
        self.assertNotIn("</script><script>", page)
        self.assertNotIn("__SWARM_", page)

    def test_actual_model_and_effort_in_each_codex_invocation(self):
        response = subprocess.CompletedProcess([], 0, '{"type":"turn.completed","usage":{}}')
        for cell in dashboard.CELLS:
            if cell in bench.AGY:
                continue
            with patch.object(subprocess, "run", return_value=response) as invoke, patch("builtins.print"):
                bench.invoke(cell, "task", [])
            args = invoke.call_args.args[0]
            self.assertEqual(args[args.index("-m") + 1], bench.MODELS[cell])
            self.assertIn(f'model_reasoning_effort="{bench.effort(cell)}"', args)
            self.assertIn("--json", args)
        self.assertEqual(bench.effort("sol"), "medium")
        self.assertEqual(bench.effort("sol-max"), "max")
        self.assertEqual(bench.effort("luna-low"), "low")

    def test_unique_cells_and_native_efforts(self):
        self.assertEqual(len({(bench.MODELS[c], bench.effort(c)) for c in bench.CELLS}), 29)
        self.assertNotIn("astra", bench.CELLS)
        self.assertNotIn("carbon-xhigh", bench.CELLS)
        self.assertFalse(any("ultra" in cell for cell in bench.CELLS))
        response = subprocess.CompletedProcess([], 0, '{"status":"SUCCESS"}')
        for cell, model in bench.AGY.items():
            with patch.object(subprocess, "run", return_value=response) as invoke, patch("builtins.print"):
                bench.invoke(cell, "task", [])
            args = invoke.call_args.args[0]
            self.assertEqual(args[args.index("--effort") + 1], bench.effort(cell))
            self.assertEqual(args[args.index("--model") + 1], model)
            self.assertTrue(model.endswith("-" + bench.effort(cell)))

    def test_replay_partitions_preserve_all_issues_and_file_ownership(self):
        for partition in (list(groups()), bench.GROUPS[5]):
            self.assertEqual(sorted(sum(partition, [])), list(bench.IDS))
            owned = [p for part in partition for p in bench.paths(part)]
            self.assertEqual(len(owned), len(set(owned)))
