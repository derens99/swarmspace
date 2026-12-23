"""No provider calls. Check feedback isolation, paired trials and dashboard launch bounds."""
import fcntl
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import provider_lab as lab


class LabTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.root = Path(folder.name)

    def test_config_is_closed_and_bounded(self):
        lab.validate(lab.DEFAULTS)
        for option in (dict(effort="high"), dict(passes=3), dict(rounds=True), dict(strategy="other"),
                       dict(verification="off"), dict(source="/tmp"), dict(feedback="withheld")):
            with self.assertRaises(ValueError):
                lab.validate(dict(lab.DEFAULTS, **option))
        self.assertEqual(lab.treatments(dict(lab.DEFAULTS, strategy="mail")), ["review", "peer"])
        self.assertEqual(lab.treatments(dict(lab.DEFAULTS, passes=0)), ["verify"])
        self.assertEqual(lab.treatments(dict(lab.DEFAULTS, passes=0, verification="off")), [])

    def test_same_files_same_group_with_real_dependency_and_optional_mail(self):
        for k in ("B09", "B16"):
            (self.root / f"check-{k}.log").write_text("public evidence")
        for arm, n in (("solo", 1), ("review", 2), ("peer", 2)):
            files, targets = lab.tasks(self.root, self.root, ["B16", "B09"], "diagnostics", arm)
            self.assertEqual(targets, [["B09", "B16"]])
            self.assertEqual(len(files), n)
            body = Path(files[0]).read_text()
            self.assertIn("public evidence", body)
            self.assertEqual("sh .swarm/ask review-b09" in body, arm == "peer")
            if n == 2:
                review = Path(files[1]).read_text()
                self.assertIn("depends_on: [fix-b09]", review)
                self.assertEqual("sh .swarm/reply" in review, arm == "peer")

    def test_suite_failure_routes_to_its_module_and_respects_feedback_mode(self):
        (self.root / "check-gate.log").write_text("FAILED tests/test_dictutils.py::test_setdefault")
        assignments = list(lab.assignments(self.root, ["gate"], "ids"))
        self.assertEqual(len(assignments), 1)
        group, text = assignments[0]
        self.assertIn(12, group)
        self.assertNotIn("test_setdefault", text)
        with self.assertRaises(ValueError):
            list(lab.assignments(self.root, ["private-B12"], "diagnostics"))

    def test_verification_never_exposes_private_checks(self):
        for mode, expected in (("both", 21), ("public", 20), ("suite", 1), ("off", 0)):
            def probe(root, tree, scripts, key, label):
                self.assertFalse(any(k.startswith("private-") for k in scripts))
                return int(key == "B01")
            scripts = {k: "true" for k in [*lab.KEYS, "gate", "private-B01"]}
            with patch.object(lab.bench, "checks", return_value=scripts), \
                    patch.object(lab.bench, "materialize", return_value=({}, self.root)), \
                    patch.object(lab.bench.project, "probe", side_effect=probe) as mock:
                result = lab.verify(self.root, self.root, mode)
                self.assertEqual(mock.call_count, expected)
                self.assertEqual(result["failed"], ["B01"] if expected > 1 else [])

    def test_lab_cannot_overlap_study(self):
        with (self.root / ".comparison.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            with self.assertRaises(BlockingIOError):
                lab.launch(self.root, (), lab.DEFAULTS)

    def test_live_queue_counts_events_without_content(self):
        run = self.root / "r1-peer-1/run"
        journal = run / "communication/journal"
        journal.mkdir(parents=True)
        (journal / "001.json").write_text(json.dumps({"payload": {"kind":"question", "body":"secret"}}))
        (run / "events.jsonl").write_text(
            '{"kind":"task","data":{"agent":"agent-1","name":"fix-b09"}}\n'
            '{"event":"worker_phase","agent":"agent-1","phase":"runner"}\n{"partial"')
        queue = lab.live_queue(self.root)
        self.assertEqual(queue["questions"], 1)
        self.assertEqual(queue["jobs"][0]["state"], "Editing")
        self.assertNotIn("secret", str(queue))

    def test_one_problem_configurable_roster(self):
        for size in range(1, 6):
            lab.validate(dict(mode="focus", effort="medium", agents=size))
            paths = lab.provider_focus.tasks(self.root, 12, size)
            self.assertEqual(len(paths), size)
            for investigator in paths[:-1]:
                body = Path(investigator).read_text()
                self.assertIn("sh .swarm/ask editor", body)
                self.assertIn("Do not edit files", body)
                self.assertNotIn("B11", body)
            editor = Path(paths[-1]).read_text()
            self.assertIn("B12", editor)
            self.assertIn("boltons/urlutils.py", editor)
            self.assertNotIn("B11", editor)
            self.assertEqual("depends_on:" in editor, size > 1)
            self.assertEqual("sh .swarm/inbox" in editor, size > 1)
            if size > 1:
                self.assertIn("depends_on: [" + ", ".join(Path(p).stem for p in paths[:-1]) + "]", editor)
        for invalid in (0, -1, 6, True, 2.5, "3"):
            with self.assertRaises(ValueError):
                lab.validate(dict(mode="focus", effort="medium", agents=invalid))

    def test_concurrent_workers_all_start_on_one_issue(self):
        config = dict(mode="together", effort="medium", start=1, agents=5)
        for n in (1, 5, 10):
            lab.validate(dict(config, agents=n))
            paths = lab.provider_focus.tasks(self.root, 3, n, concurrent=True)
            self.assertEqual(len(set(paths)), n)
            for path in paths:
                text = Path(path).read_text()
                self.assertIn("Work solely on B03", text)
                self.assertNotIn("depends_on:", text)
                self.assertEqual("sh .swarm/ask editor" in text, path != paths[-1])
        for option in (dict(agents=11), dict(start=2), dict(start=17), dict(agents=False)):
            with self.assertRaises(ValueError):
                lab.validate(dict(config, **option))

    def test_overlap_requires_every_runner(self):
        run = self.root / "run"
        run.mkdir()
        for start, expected in ((3, 5), (10, 0)):
            events = [dict(event="worker_phase", agent=agent, phase=phase, t_ms=t)
                      for agent, lo, hi in [(1, 1, 8), (2, start, 11)]
                      for phase, t in [("runner", lo), ("queued", hi)]]
            (run / "events.jsonl").write_text("\n".join(map(json.dumps, events)))
            self.assertEqual(lab.provider_focus.concurrency(self.root, 2)["overlap_ms"], expected)
            self.assertIsNone(lab.provider_focus.concurrency(self.root, 3)["overlap_ms"])

    def test_one_issue_workshop_routes_questions_and_limits_editor_checks(self):
        config = dict(mode="workshop", agents=5, issue=3, effort="medium")
        lab.validate(config)
        for option in (dict(agents=2), dict(issue=21), dict(issue=True), dict(start=1)):
            with self.assertRaises(ValueError):
                lab.validate(dict(config, **option))
        paths = lab.provider_focus.workshop_tasks(self.root, 3, 5)
        self.assertEqual(len(paths), 5)
        roles = [Path(p).stem for p in paths[:-1]]
        for index, path in enumerate(paths):
            text = Path(path).read_text()
            self.assertNotIn("depends_on:", text)
            self.assertIn("Work solely on B03", text)
            self.assertIn("sh .swarm/notes", text)
            if index < 4:
                self.assertIn("sh .swarm/ask " + roles[(index + 1) % 4], text)
                self.assertNotIn("accept:", text)
            else:
                self.assertIn("sh .swarm/broadcast", text)
                self.assertIn("accept: sh ", text)
        examples = (self.root / "examples.sh").read_text()
        self.assertNotIn("private-", examples)
        self.assertIn("indent(sample", examples)
        self.assertNotIn("indent(sample", lab.provider_focus.acceptance(2))

    def test_workshop_tracks_unique_reviews_without_exporting_notes(self):
        run = self.root / "run"
        run.mkdir()
        (run / "notes.tsv").write_text("agent-1\tPROPOSAL secret\nagent-1\tPROPOSAL again\n"
                                       "agent-2\tREVIEW secret\nagent-5\tDECISION secret\n")
        events = [dict(kind=kind, task_id=f"agent-{sender}", recipient_id=f"agent-{to}", thread_id=thread)
                  for kind, sender, to, thread in [
                      ("question", 5, 1, 1), ("reply", 1, 5, 1), ("question", 5, 2, 2),
                      ("question", 1, 2, 3), ("reply", 2, 1, 3), ("reply", 2, 1, 3)]]
        (run / "summary.json").write_text(json.dumps({"collaboration": {"events": events}}))
        details = lab.participation(self.root, 5, workshop=True)
        self.assertEqual(details["notes"], dict(proposal=1, review=1, decision=1))
        self.assertEqual((details["senders"], details["peer_pairs"]), (1, 1))
        self.assertNotIn("secret", str(details))

    def test_repair_input_excludes_private_results_and_non_review_messages(self):
        run = self.root / "r-B03/run"
        run.mkdir(parents=True)
        (run / "notes.tsv").write_text("agent-1\tREVIEW visible\nagent-5\tDECISION omitted\n")
        (run / "train-1-1.log").write_text("AssertionError: example failed\n")
        (run.parent / "probe-private-B03.log").write_text("AssertionError: withheld\n")
        evidence = lab.provider_focus.review_feedback(self.root, "B03", 5)
        self.assertIn("REVIEW visible", evidence)
        self.assertIn("example failed", evidence)
        self.assertNotIn("withheld", evidence)
        self.assertNotIn("omitted", evidence)
        with self.assertRaises(ValueError):
            lab.launch(self.root, (), dict(mode="workshop", issue=3, agents=5, effort="medium",
                                           feedback_from="../luna-test"))

    def test_count_distinct_investigators_and_matching_replies(self):
        run = self.root / "run"
        run.mkdir()
        events = [dict(kind=kind, task_id=f"agent-{sender}", recipient_id=f"agent-{to}", thread_id=thread)
                  for kind, sender, to, thread in [
                      ("question", 1, 5, 1), ("question", 1, 5, 2), ("question", 3, 5, 3),
                      ("question", 4, 1, 4), ("reply", 5, 1, 2), ("reply", 5, 3, 99)]]
        (run / "summary.json").write_text(json.dumps({"collaboration": {"events": events}}))
        self.assertEqual(lab.participation(self.root, 5), dict(senders=2, answered=1))

    def test_focus_advances_on_visible_checks_only(self):
        # A withheld miss cannot influence the next checkout. A suite or example failure must.
        seen = []
        def checkout(source, dest, tip):
            seen.append(tip)

        def dispatch(root, *args, **kwargs):
            self.assertEqual(kwargs["collaboration"], "messages")
            return {"tip": root.name}

        def probe(root, tree, scripts, name, label):
            self.assertEqual(list(scripts), [name])
            return int(name in ("private-B01", "B02") or (name == "gate" and root.name == "r-B03"))

        config = dict(mode="focus", agents=3, effort="medium")
        scripts = {name: "true" for name in ["gate", *lab.KEYS, *("private-" + k for k in lab.KEYS)]}
        with patch.object(lab.bench, "IDS", [1, 2, 3]), \
                patch.object(lab.bench, "checks", return_value=scripts), \
                patch.object(lab.bench.run, "checkout", side_effect=checkout), \
                patch.object(lab.bench.run, "git", return_value=b""), \
                patch.object(lab.bench, "dispatch", side_effect=dispatch), \
                patch.object(lab.bench, "materialize", return_value=({}, self.root)), \
                patch.object(lab.bench.project, "probe", side_effect=probe), \
                patch.object(lab, "measure", return_value={}), \
                patch.object(lab.provider_focus, "concurrency", return_value={}), \
                patch.object(lab, "grade", return_value={"correct": []}):
            lab.experiment(self.root, self.root, None, self.root, config)
        self.assertEqual(seen, [lab.bench.BASE, "r-B01", "r-B01", "r-B01"])
        result = lab.read(self.root / "lab.json")
        self.assertEqual([item["kept"] for item in result["issues"]], [True, False, False])
        self.assertEqual(result["phase"], "Complete")

    def test_pair_summary_uses_journal_not_model_claims(self):
        run = self.root / "run"
        run.mkdir()
        events = [dict(kind="question", task_id="agent-1", recipient_id="agent-2", body="hidden"),
                  dict(kind="reply", task_id="agent-2", recipient_id="agent-1"),
                  dict(kind="reply", task_id="agent-4", recipient_id="agent-3")]
        (run / "summary.json").write_text(json.dumps({"collaboration": {"events": events}}))
        (run / "results.tsv").write_text("agent-1\taccepted\nagent-2\tno_changes\n")
        pair, = lab.pairs(self.root, [["B04", "B17"]])
        self.assertEqual((pair["questions"], pair["replies"]), (1, 1))
        self.assertEqual(pair["review"], "no_changes")
        self.assertNotIn("hidden", str(pair))
