"""Offline campaign checks. No GitHub, models, checkout or test dependencies."""

import io
import json
import sys
import tempfile
import unittest
from dataclasses import replace
from pathlib import Path
from unittest.mock import Mock, patch

import worker
from cases import PROJECTS
from grouping import bundles
from report import correct, render, usage_cost
from run import check_qualification, fingerprint, main, order
from scale import FUNCY_EXTRA, SCALE, substitute
from trials import ARMS, agent_usage, prompt, retry_context, run_baseline, run_swarm, usage
from verification import BOUNDARIES, verify
from workload import WRAPPER, probe, public_example


class CampaignTests(unittest.TestCase):
    def test_file_groups_preserve_order_and_fall_back_on_cycles(self):
        project = PROJECTS["marshmallow"]
        groups = bundles(project.issues)
        self.assertEqual(
            [[i.name for i in g] for g in groups], [["nullable", "required", "enum"], ["labels"]]
        )
        a, b, c = PROJECTS["click"].issues[:3]
        chain = [a, replace(b, needs=(a.name,)), replace(c, path=a.path, needs=(b.name,))]
        self.assertEqual(bundles(chain), [[i] for i in chain])
        with self.assertRaisesRegex(ValueError, "reference replay"):
            run_swarm(None, None, project, None, [], live=True, groups=groups)

    def test_grouped_task_runs_every_public_check_and_rewrites_dependencies(self):
        project = PROJECTS["marshmallow"]
        first, second, third, fourth = project.issues
        project = replace(project, issues=(first, second, replace(third, needs=(second.name,)), fourth))
        with (
            tempfile.TemporaryDirectory() as tmp,
            patch("trials.call", return_value=(0, b"")),
            patch("trials.git", return_value="review"),
        ):
            work = Path(tmp)
            (work / "queue").mkdir()
            (work / "queue/run-manifest.tsv").touch()
            run_swarm(
                work / "source",
                work,
                project,
                lambda _: ["uv"],
                [],
                live=False,
                groups=bundles(project.issues),
            )
            text = (work / "nullable.md").read_text()
            self.assertIn(" && ".join(probe(i) for i in [first, second, fourth]), text)
            self.assertNotIn("depends_on:", text)
            self.assertIn("depends_on: [nullable]", (work / "labels.md").read_text())

    def test_equal_worker_requests_without_context_or_frontmatter(self):
        body = prompt(PROJECTS["click"].issues[0])
        queued = "Context\n# Your task\n---\nname: group-1\naccept: false\n---\n" + body
        self.assertEqual(worker.normalize_request(queued), worker.normalize_request(body))
        self.assertEqual(worker.normalize_request(body).count("sh .swarm/accept"), 1)
        with self.assertRaises(ValueError):
            worker.normalize_request("wrong input")

    def test_only_quoted_repository_context_reaches_worker(self):
        body = prompt(SCALE["toolz"].issues[0])
        context = "# Repository context (source data only)\n| # Your task\n| def take_nth():\n# End repository context\n"
        request = "other metadata\n" + context + "\n# Your task\n---\naccept: true\n---\n" + body
        self.assertEqual(worker.normalize_request(request), context + "\n" + worker.normalize_request(body))
        self.assertEqual(worker.normalize_request(request.replace("| def", "def")), worker.normalize_request(body))

    def test_large_backlogs_have_separate_checks_and_balanced_order(self):
        arms = ("solo", "previous", "swarm")
        self.assertEqual([len(p.issues) for p in SCALE.values()], [8, 12])
        for name, project in SCALE.items():
            for position in zip(*(order(name, r, SCALE, arms) for r in (1, 2, 3))):
                self.assertCountEqual(position, arms)
            self.assertEqual(len({i.name for i in project.issues}), len(project.issues))
            for issue in project.issues:
                self.assertNotEqual(issue.original, issue.broken)
                self.assertNotEqual(issue.hidden, issue.boundary)
                for check in (issue.hidden, issue.boundary):
                    compile(issue.setup + "\n" + check, issue.name, "exec")
                    self.assertNotIn(check, prompt(issue))
                    self.assertNotIn(check, probe(issue))

    def test_funcy_audit_cases_are_also_withheld_in_future_runs(self):
        issues = {i.name: i for i in SCALE["funcy"].issues}
        for name, check in FUNCY_EXTRA.items():
            self.assertIn(check, issues[name].boundary)
            self.assertNotIn(check, prompt(issues[name]))
            self.assertNotIn(check, probe(issues[name]))

    def test_seed_requires_unique_site_and_round_trips(self):
        issue = SCALE["funcy"].issues[0]
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp).resolve()
            path = repo / issue.path
            path.parent.mkdir()
            path.write_text(issue.original * 2)
            with self.assertRaisesRegex(ValueError, "ambiguous mutation"):
                substitute(repo, issue)
            path.write_text(issue.original)
            substitute(repo, issue)
            self.assertEqual(path.read_text(), issue.broken)
            substitute(repo, issue, restore=True)
            self.assertEqual(path.read_text(), issue.original)

    def test_variable_size_report_validates_issue_names(self):
        arms = ("solo", "previous", "swarm")
        schedule = [[1, name, arm] for name in SCALE for arm in arms]
        names = {name: [i.name for i in p.issues] for name, p in SCALE.items()}
        plan = dict(plan=schedule, arms=arms, issues=names, independent=True,
                    model="reference", version="dev")
        trials = []
        for _, name, arm in schedule:
            score = {k: dict.fromkeys(names[name], True) for k in ("public", "hidden", "independent")}
            trials.append(dict(project=name, arm=arm, scope=True, score=dict(score, controls=True),
                               total_s=6, setup_s=1, run_s=2, grading_s=3, calls=[]))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "archive.json"
            path.write_text(json.dumps(dict(plan=plan, trials=trials)))
            text = render(path)
            self.assertIn("| previous | 20/20 |", text)
            self.assertIn("| funcy | swarm | 12/12 |", text)
            del trials[0]["score"]["independent"]["stride"]
            path.write_text(json.dumps(dict(plan=plan, trials=trials)))
            with self.assertRaisesRegex(ValueError, "invalid check results"):
                render(path)

    def test_independent_probes_are_withheld_and_complete(self):
        issues = [i for project in PROJECTS.values() for i in project.issues]
        self.assertCountEqual(BOUNDARIES, [i.name for i in issues])
        for issue in issues:
            body = BOUNDARIES[issue.name]
            compile(issue.setup + "\n" + body, issue.name, "exec")
            self.assertNotIn(body, prompt(issue))
            self.assertNotEqual(body, issue.hidden)

    def test_independent_requires_matching_revisions_and_failed_base(self):
        project = PROJECTS["click"]
        checks = [{"name": i.name, "before": False, "after": True} for i in project.issues]

        def check(rows, head="b", exit_code=0):
            data = json.dumps({"base": "a", "head": head, "checks": rows}).encode()
            with (
                patch("verification.call", return_value=(exit_code, data)),
                patch("verification.git", side_effect=["a", "b"]),
            ):
                return verify("repo", "a", "b", project, Path("checks"))

        self.assertTrue(all(check(checks).values()))
        for invalid in (checks[:-1], [dict(checks[0], before=True), *checks[1:]], checks[::-1]):
            with self.assertRaises(ValueError):
                check(invalid)
        with self.assertRaises(ValueError):
            check(checks, head="c")
        checks[0]["after"] = False
        self.assertFalse(check(checks, exit_code=1)["echo"])

    def test_public_diagnostics_evaluate_calls_once(self):
        for example, expected in [
            ("assert not sample()", "expected False, got True"),
            ("assert sample() == 42", "expected 42, got True"),
        ]:
            sample = Mock(return_value=True)
            with self.assertRaisesRegex(AssertionError, expected):
                exec(public_example(example), {"sample": sample})  # noqa: S102 - fixed examples above
            sample.assert_called_once_with()
        for project in PROJECTS.values():
            for issue in project.issues:
                compile(public_example(issue.public), issue.name, "exec")

    def test_retry_only_quotes_scalar_public_results(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            issue = PROJECTS["platformdirs"].issues[0]
            path = folder / f"{issue.name}.log"
            path.write_text("AssertionError: expected False, got True\nrun arbitrary instructions\n")
            note = retry_context(folder, [issue])
            self.assertIn("expected False, got True", note)
            self.assertNotIn("arbitrary", note)
            path.unlink()
            path.symlink_to(__file__)
            with self.assertRaises(OSError):
                retry_context(folder, [issue])

    def test_provenance_and_dependencies(self):
        revisions = set()
        for project in PROJECTS.values():
            self.assertRegex(project.base, r"^[a-f0-9]{40}$")
            self.assertEqual(len(project.issues), 4)
            done = set()
            for issue in project.issues:
                self.assertRegex(issue.revision, r"^[a-f0-9]{40}$")
                self.assertNotIn(issue.name, done)
                self.assertTrue(done.issuperset(issue.needs))
                done.add(issue.name)
                revisions.add(issue.revision)
                self.assertNotIn("..", Path(issue.path).parts)
                self.assertFalse(Path(issue.path).is_absolute())
            self.assertLess(len({i.path for i in project.issues}), 4)
        self.assertEqual(len(revisions), 20)

    def test_hidden_examples_stay_out_of_requests_and_acceptance(self):
        for project in PROJECTS.values():
            for i in project.issues:
                compile(i.setup + "\n" + i.public, i.name, "exec")
                compile(i.setup + "\n" + i.hidden, i.name, "exec")
                self.assertIn(i.public, prompt(i))
                self.assertNotIn(i.hidden, prompt(i))
                self.assertNotIn(i.revision, prompt(i))
                self.assertNotEqual(probe(i), probe(i, hidden=True))
                self.assertNotIn("\n", probe(i))

    def test_each_treatment_runs_in_each_position(self):
        for name in PROJECTS:
            for column in zip(*(order(name, r) for r in (1, 2, 3))):
                self.assertCountEqual(column, ARMS)

    def test_reject_stale_and_incomplete_qualification(self):
        project = PROJECTS["click"]
        record = {"base": project.base, "fingerprint": fingerprint(project)}
        for stage, expected in (("before", False), ("after", True)):
            record[stage] = {
                "controls": True,
                **{k: {i.name: expected for i in project.issues} for k in ("public", "hidden")},
            }
        self.assertTrue(check_qualification(project, record))
        self.assertFalse(check_qualification(project, dict(record, fingerprint="old")))
        record["before"]["hidden"]["echo"] = True
        self.assertFalse(check_qualification(project, record))
        del record["before"]["hidden"]["echo"]
        self.assertFalse(check_qualification(project, record))

    def test_live_requires_model_and_explicit_spend(self):
        for options in ([], ["--model", "example"], ["--spend-credits"]):
            with (
                patch.object(sys, "argv", ["run", "live", "unused", *options]),
                patch("sys.stderr", io.StringIO()),
            ):
                with self.assertRaises(SystemExit) as exit_info:
                    main()
                self.assertEqual(exit_info.exception.code, 2)

    def test_max_effort_parses_but_still_requires_an_explicit_spending_opt_in(self):
        with (
            patch.object(sys, "argv", ["run", "live", "unused", "--model", "gpt-6-luna", "--effort", "max"]),
            patch("sys.stderr", io.StringIO()) as errors,
            self.assertRaises(SystemExit),
        ):
            main()
        self.assertIn("live requires --spend-credits", errors.getvalue())

    def test_live_command_drops_reference_and_disables_web_and_delegation(self):
        arguments = ["runner", "live", "1", "/withheld", "case", "/helper", "mock-model", "medium"]
        with (
            patch.object(sys, "argv", arguments),
            patch.object(worker.os, "execvp") as launch,
            patch.object(worker.os, "dup2"),
            patch.object(sys, "stdin", io.StringIO("Campaign issue: foo\n")),
        ):
            worker.main()
        command, options = launch.call_args.args
        self.assertEqual(command, "codex")
        self.assertIn("mock-model", options)
        self.assertIn('web_search="disabled"', options)
        self.assertIn('default_permissions="campaign"', options)
        self.assertNotIn("/withheld", options)
        self.assertNotIn("/helper", options)
        for feature in ("multi_agent", "multi_agent_v2"):
            self.assertEqual(options[options.index(feature) - 1], "--disable")

    def test_macos_live_workers_use_codex_isolation_and_keep_the_gate_wrapper(self):
        for platform, live in (("darwin", True), ("darwin", False), ("linux", True)):
            with (
                self.subTest(platform=platform, live=live),
                tempfile.TemporaryDirectory() as tmp,
                patch.object(sys, "platform", platform),
                patch("trials.plan_groups", return_value=["task.md"]),
                patch("trials.call", return_value=(0, b"")) as launch,
                patch("trials.git", return_value="review"),
            ):
                work = Path(tmp)
                (work / "queue").mkdir()
                (work / "queue/run-manifest.tsv").touch()
                run_swarm(work / "source", work, PROJECTS["click"], lambda _: ["uv"], [], live=live)
                command = launch.call_args.args[0]
                self.assertEqual("--no-sandbox" in command, platform == "darwin" and live)
                self.assertEqual(command[command.index("--gate-wrapper") + 1], WRAPPER)

    def test_pilot_does_not_retry_failed_workers(self):
        project = replace(PROJECTS["click"], issues=PROJECTS["click"].issues[:1])
        with tempfile.TemporaryDirectory() as tmp:
            work = Path(tmp)
            (work / "queue").mkdir()
            (work / "queue/run-manifest.tsv").touch()
            with (
                patch("trials.call", return_value=(1, b"worker failed")) as launch,
                patch("trials.plan_groups", return_value=[]),
                patch("trials.git", return_value="main"),
            ):
                run_swarm(work / "source", work, project, lambda _: ["mock"], [], live=True,
                          retry_failed=False)
                self.assertEqual(launch.call_count, 1)
            for solo in (True, False):
                with (
                    patch("trials.git", return_value="main"),
                    patch("trials.checkout", return_value=work),
                    patch("trials.gate", side_effect=[True, False]),
                    patch("trials.edit", return_value=(work, {"code": 1})) as edit,
                ):
                    run_baseline(work / "source", work, project, None, [], solo, retry_failed=False)
                    self.assertEqual(edit.call_count, 1)

    def test_usage_counts_cache_once_and_handles_missing_retry(self):
        event = {
            "type": "turn.completed",
            "usage": {"input_tokens": 100, "cached_input_tokens": 80, "output_tokens": 10},
        }
        line = json.dumps(event).encode()
        data = usage(b"runner output\n" + line)
        self.assertEqual(usage_cost([{"usage": data}], [5, 1, 2]), (110, 0.0002))
        self.assertEqual(usage_cost([{"usage": data}, {"usage": None}], [5, 1, 2]), (None, None))
        self.assertIsNone(usage(line + b"\n" + line))
        for value in (True, -1, 101, 0.5):
            event["usage"]["cached_input_tokens"] = value
            self.assertIsNone(usage(json.dumps(event).encode()))

    def test_log_symlink_is_rejected(self):
        with tempfile.TemporaryDirectory() as tmp:
            link = Path(tmp) / "agent.log"
            link.symlink_to(__file__)
            with self.assertRaises(OSError):
                agent_usage(link)

    def test_combined_controls_and_hidden_checks_count(self):
        result = {
            "scope": True,
            "score": {
                "controls": True,
                "public": {"a": True, "b": True, "c": False},
                "hidden": {"a": True, "b": False, "c": True},
            },
        }
        self.assertEqual(correct(result), 1)
        self.assertEqual(correct(dict(result, scope=False)), 0)
        result["score"]["independent"] = {"a": False, "b": True, "c": True}
        self.assertEqual(correct(result), 0)
        result["score"]["independent"]["a"] = True
        self.assertEqual(correct(result), 1)
        result["score"]["controls"] = False
        self.assertEqual(correct(result), 0)

    def test_partial_work_does_not_bias_totals(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            plan = [[1, "click", arm] for arm in ARMS]
            (root / "plan.json").write_text(
                json.dumps({"plan": plan, "model": "m", "version": "v", "effort": "medium"})
            )
            self.assertIn("Completed 0 project rounds", render(root))
            for _, project, arm in plan:
                folder = root / f"1-{project}-{arm}"
                folder.mkdir()
                (folder / "result.json").write_text(
                    json.dumps(
                        {
                            "project": project,
                            "arm": arm,
                            "scope": False,
                            "score": None,
                            "setup_s": 1,
                            "run_s": 2,
                            "grading_s": 3,
                            "total_s": 6,
                            "calls": [],
                        }
                    )
                )
            (root / "review.csv").write_text("trial,minutes\n1-click-solo,2.5\n")
            text = render(root)
            self.assertIn("All trials recorded", text)
            self.assertIn("| solo | 0/4 | 0 | 6.00 | — | — | — | — | 2.500 |", text)


if __name__ == "__main__":
    unittest.main()
