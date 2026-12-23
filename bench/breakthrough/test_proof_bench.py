"""Unit tests for bench/breakthrough/proof_bench.py (no compiled swarm binary required)."""
from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import proof_bench as pb


class EnvAndParserTests(unittest.TestCase):
    def test_clean_env_strips_git_and_swarm_vars(self):
        old_git = os.environ.get("GIT_DIR")
        old_swarm = os.environ.get("SWARM_HOME")
        try:
            os.environ["GIT_DIR"] = "/tmp/should-not-leak"
            os.environ["SWARM_HOME"] = "/tmp/real-swarm-home"
            env = pb.clean_env({"SWARM_HOME": "/tmp/isolated-home"})
            self.assertNotIn("GIT_DIR", env)
            self.assertEqual(env["SWARM_HOME"], "/tmp/isolated-home")
            self.assertEqual(env["PYTHONDONTWRITEBYTECODE"], "1")
        finally:
            if old_git is None:
                os.environ.pop("GIT_DIR", None)
            else:
                os.environ["GIT_DIR"] = old_git
            if old_swarm is None:
                os.environ.pop("SWARM_HOME", None)
            else:
                os.environ["SWARM_HOME"] = old_swarm

    def test_read_results_rows_and_sensitivity_and_events(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "results.tsv").write_text(
                "agent-1\taccepted\t0.1\t0.2\t0.0\t0.1\t0.2\tabcdef1\t-\t0.0\n"
                "agent-2\ttests_failed\t0.1\t0.2\t0.0\t0.1\t0.2\t1234567\t-\t0.0\n"
                "# task_final\tagent-2\ttests_failed\t1234567\tSSI hazard on compute_discount\n",
                encoding="utf-8",
            )
            parsed = pb.read_results_rows(root)
            self.assertEqual(len(parsed["workers"]), 2)
            self.assertEqual(parsed["workers"][0]["outcome"], "accepted")
            self.assertEqual(parsed["workers"][1]["outcome"], "tests_failed")
            self.assertEqual(len(parsed["task_finals"]), 1)
            self.assertIn("compute_discount", parsed["task_finals"][0]["detail"])

            (root / "sensitivity.tsv").write_text(
                "1700000001\tbilling.py\ttest_tax_positive\tmutant\n"
                "1700000002\tshipping.py\ttest_free_shipping_threshold\tmutant\n",
                encoding="utf-8",
            )
            edges = pb.read_sensitivity_tsv(root)
            self.assertEqual(len(edges), 2)
            self.assertEqual(edges[0]["file"], "billing.py")
            self.assertEqual(edges[1]["source"], "mutant")

            (root / "events.jsonl").write_text(
                '{"event":"ssi_hazard","symbols":["compute_discount"]}\nnot-json\n',
                encoding="utf-8",
            )
            events = pb.read_events_jsonl(root)
            self.assertEqual(len(events), 1)
            self.assertEqual(events[0]["symbols"], ["compute_discount"])

    def test_write_scripted_tasks_runs_deterministically(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tasks, worker, manifest = pb.write_scripted_tasks(
                root / "tasks",
                [
                    {
                        "name": "sample_task",
                        "sleep_s": 0.0,
                        "files": {"sub/out.txt": "hello\n"},
                    }
                ],
            )
            worktree = root / "tree"
            worktree.mkdir()
            proc = pb.run_cmd(
                [sys.executable, "-B", str(worker), str(manifest)],
                cwd=worktree,
                stdin_text=tasks[0].read_text(encoding="utf-8"),
            )
            self.assertEqual(proc.returncode, 0, proc.stderr)
            self.assertEqual((worktree / "sub/out.txt").read_text(encoding="utf-8"), "hello\n")


class FixtureCorrectnessTests(unittest.TestCase):
    def test_exp1_weak_test_misses_target_mutants_and_strong_test_kills_all(self):
        fix = pb.build_exp1_fixture()
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            pb.init_git_repo(repo, fix["base_files"])
            self.assertEqual(
                pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo).returncode,
                0,
            )

            # Weak test passes on unmutated code AND still passes on each of the
            # 5 targeted boundary/overflow/whitespace mutants!
            pb.write_files(repo, fix["weak_files"])
            self.assertEqual(
                pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo).returncode,
                0,
            )
            mutations = [
                ("if percent <= 47:", "if percent < 47:"),
                ("if percent <= 64:", "if percent < 64:"),
                ("if percent <= -9223372036854775808:", "if percent < -9223372036854775808:"),
                ("return abs(percent - target)", "return (percent - target)"),
                ("return raw.strip()", "return raw.strip('\\0')"),
            ]
            for before, after in mutations:
                mutated = fix["weak_files"]["domain.py"].replace(before, after, 1)
                self.assertNotEqual(mutated, fix["weak_files"]["domain.py"])
                pb.write_files(repo, {"domain.py": mutated})
                weak_rc = pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo).returncode
                self.assertEqual(
                    weak_rc, 0, f"weak test unexpectedly killed mutant {before!r} -> {after!r}"
                )

            # Strong test passes on unmutated code AND kills EVERY mutant (including arithmetic).
            pb.write_files(repo, fix["strong_files"])
            self.assertEqual(
                pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo).returncode,
                0,
            )
            all_mutations = mutations + [("return abs(percent - target)", "return abs(percent + target)")]
            for before, after in all_mutations:
                mutated = fix["strong_files"]["domain.py"].replace(before, after, 1)
                pb.write_files(repo, {"domain.py": mutated})
                strong_rc = pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo).returncode
                self.assertNotEqual(
                    strong_rc, 0, f"strong test failed to kill mutant {before!r} -> {after!r}"
                )

    def test_exp2_caid_write_skew_merges_cleanly_but_breaks_full_suite(self):
        fix = pb.build_exp2_fixture(stagger_s=0.0)
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            base = pb.init_git_repo(repo, fix["base_files"])
            self.assertEqual(pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo).returncode, 0)

            # Worker 1 lands on main and passes full suite.
            pb.commit_files(repo, fix["tasks"][0]["files"], "worker1")
            self.assertEqual(pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo).returncode, 0)

            # Worker 2 branches from base, passes full suite on base.
            pb.git(repo, "checkout", "-qb", "w2", base)
            w2_sha = pb.commit_files(repo, fix["tasks"][1]["files"], "worker2")
            self.assertEqual(pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo).returncode, 0)

            # Cherry-picking Worker 2 onto Worker 1 has ZERO textual conflict.
            pb.git(repo, "checkout", "-q", "main")
            pb.git(repo, "cherry-pick", w2_sha)

            # Narrowed test_checkout.py STILL passes (mocked)!
            narrow = pb.run_cmd(["python3", "-m", "unittest", "tests/test_checkout.py"], cwd=repo)
            self.assertEqual(narrow.returncode, 0, narrow.stderr)

            # Full suite catches the cross-file TypeError!
            full = pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo)
            self.assertNotEqual(full.returncode, 0)
            self.assertIn("TypeError", full.stderr + full.stdout)

    def test_exp3_all_subcases_produce_nonempty_diff3_base_hunks(self):
        cases = pb.build_exp3_fixtures(stagger_s=0.0)
        self.assertEqual(len(cases), 4)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for case in cases:
                # Check that every conflicted file produces a diff3 block with |base| > 0
                # so UnionMode::AppendOnly is genuinely defeated.
                shared_files = set(case["tasks"][0]["files"]) & set(case["tasks"][1]["files"])
                self.assertTrue(shared_files, f"{case['id']} must conflict on shared files")
                for rel in sorted(shared_files):
                    scratch = root / f"{case['id']}-{rel.replace('/', '_')}"
                    scratch.mkdir(parents=True, exist_ok=True)
                    (scratch / "base").write_text(case["base_files"][rel], encoding="utf-8")
                    (scratch / "ours").write_text(case["tasks"][0]["files"][rel], encoding="utf-8")
                    (scratch / "theirs").write_text(case["tasks"][1]["files"][rel], encoding="utf-8")
                    merged = pb.run_cmd(
                        ["git", "merge-file", "--diff3", "-p", "ours", "base", "theirs"],
                        cwd=scratch,
                    )
                    self.assertGreater(
                        merged.returncode,
                        0,
                        f"{case['id']}/{rel} should conflict in 3-way merge",
                    )
                    # Verify |base| > 0 between ||||||| and =======.
                    lines = merged.stdout.splitlines()
                    base_idx = next(i for i, ln in enumerate(lines) if ln.startswith("|||||||"))
                    sep_idx = next(i for i, ln in enumerate(lines[base_idx + 1:], base_idx + 1) if ln == "=======")
                    base_lines = lines[base_idx + 1:sep_idx]
                    self.assertGreater(
                        len(base_lines),
                        0,
                        f"{case['id']}/{rel} must have |base| > 0 to defeat AppendOnly",
                    )

    def test_exp4_loads_all_six_rust_goals_with_tracked_files(self):
        goals = pb.load_w1_to_w6_goals()
        self.assertEqual([g["key"] for g in goals], ["W1", "W2", "W3", "W4", "W5", "W6"])
        self.assertEqual([g["category"] for g in goals[:3]], ["separable"] * 3)
        self.assertEqual([g["category"] for g in goals[3:]], ["coupled"] * 3)
        for goal in goals:
            self.assertEqual(len(goal["files"]), 2)
            for rel in goal["files"]:
                self.assertTrue((pb.REPO / rel).is_file(), f"missing tracked file {rel}")
                self.assertIn(rel, goal["goal_text"])

    def test_exp5_bug_and_fix_agree_on_normal_inputs_and_diverge_on_int_min(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            repo = root / "repo"
            fix = pb.build_exp5_fixture(repo)
            tree_bug = pb.export_ref(repo, "bug", root / "bug")
            tree_fix = pb.export_ref(repo, "fix", root / "fix")

            for val in fix["normal_inputs"]:
                env = pb.clean_env({"SWARM_PROBE_INPUT": val})
                a = pb.run_cmd(["sh", "-c", fix["probe_cmd"]], cwd=tree_bug, env=env)
                b = pb.run_cmd(["sh", "-c", fix["probe_cmd"]], cwd=tree_fix, env=env)
                self.assertEqual(a.returncode, 0, a.stderr)
                self.assertEqual(b.returncode, 0, b.stderr)
                self.assertEqual(a.stdout, b.stdout)

            env_min = pb.clean_env({"SWARM_PROBE_INPUT": "-9223372036854775808"})
            a_min = pb.run_cmd(["sh", "-c", fix["probe_cmd"]], cwd=tree_bug, env=env_min)
            b_min = pb.run_cmd(["sh", "-c", fix["probe_cmd"]], cwd=tree_fix, env=env_min)
            self.assertNotEqual(a_min.returncode, 0)
            self.assertIn("OverflowError", a_min.stderr)
            self.assertEqual(b_min.returncode, 0)
            self.assertEqual(b_min.stdout.strip(), "runFocused")

    def test_exp6_fixture_emits_unittest_fail_ids_for_both_files(self):
        fix = pb.build_exp6_fixture()
        with tempfile.TemporaryDirectory() as tmp:
            repo = Path(tmp) / "repo"
            pb.init_git_repo(repo, fix["base_files"])
            for task in fix["tasks"]:
                pb.write_files(repo, task["files"])
            ok = pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo)
            self.assertEqual(ok.returncode, 0, ok.stderr)

            # Mutating billing.py fails a billing test with unittest `FAIL: ` line.
            billing_orig = (repo / "billing.py").read_text(encoding="utf-8")
            (repo / "billing.py").write_text(billing_orig.replace("<= 10", "< 10"), encoding="utf-8")
            b_fail = pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo)
            self.assertNotEqual(b_fail.returncode, 0)
            self.assertIn("FAIL: test_tax_exempt_threshold", b_fail.stderr + b_fail.stdout)
            (repo / "billing.py").write_text(billing_orig, encoding="utf-8")

            # Mutating shipping.py fails a shipping test with unittest `FAIL: ` line.
            ship_orig = (repo / "shipping.py").read_text(encoding="utf-8")
            (repo / "shipping.py").write_text(ship_orig.replace("<= 5", "< 5"), encoding="utf-8")
            s_fail = pb.run_cmd(["sh", "-c", fix["test_cmd"]], cwd=repo)
            self.assertNotEqual(s_fail.returncode, 0)
            self.assertIn("FAIL: test_free_shipping_threshold", s_fail.stderr + s_fail.stdout)


class MarkdownRenderingTests(unittest.TestCase):
    def test_render_markdown_formats_all_six_experiments(self):
        payload = {
            "platform": "test-os",
            "git_version": "git version 2.45.0",
            "swarm_binary": "/tmp/swarm",
            "swarm_version": "swarm 0.3.0 (abc123)",
            "total_wall_s": 12.34,
            "all_passed": True,
            "experiments": [
                {
                    "id": "exp1",
                    "title": "False-verified elimination (Proof-Carrying Mutation Gate)",
                    "passed": True,
                    "wall_s": 2.0,
                    "baseline": {"landed": 1},
                    "breakthrough": {
                        "weak_enforce_landed": 0,
                        "weak_verify_kill_rate_pct": 16,
                        "weak_verify_survived": 5,
                        "strong_verify_kill_rate_pct": 100,
                    },
                    "details": {},
                    "checks": [pb.make_check("c1", True, "ok")],
                },
                {
                    "id": "exp2",
                    "title": "Cross-file semantic write-skew detection (ConeLedger SSI)",
                    "passed": True,
                    "wall_s": 2.0,
                    "baseline": {"landed": 2, "shipped_broken": True},
                    "breakthrough": {
                        "escalate_hazards": 1,
                        "escalate_landed": 1,
                        "strict_hazards": 1,
                        "strict_landed": 1,
                    },
                    "details": {},
                    "checks": [pb.make_check("c2", True, "ok")],
                },
                {
                    "id": "exp3",
                    "title": "Structural 3-way merge vs AppendOnly",
                    "passed": True,
                    "wall_s": 3.0,
                    "baseline": {
                        "structural_cases_resolved": 0,
                        "structural_cases_total": 3,
                        "tasks_landed": 3,
                        "tasks_total": 6,
                    },
                    "breakthrough": {
                        "structural_cases_resolved": 3,
                        "structural_cases_total": 3,
                        "tasks_landed": 6,
                        "tasks_total": 6,
                        "control_false_resolutions": 0,
                    },
                    "details": {
                        "cases": [
                            {
                                "id": "trailing_comma",
                                "expect_structural_resolve": True,
                                "append-only": {"landed": 1, "submitted": 2},
                                "structural": {
                                    "landed": 2,
                                    "submitted": 2,
                                    "structural_merges": 2,
                                    "merged_content_valid": True,
                                },
                            }
                        ]
                    },
                    "checks": [pb.make_check("c3", True, "ok")],
                },
                {
                    "id": "exp4",
                    "title": "Zero-token static structural routing vs LLM planner tax",
                    "passed": True,
                    "wall_s": 0.4,
                    "baseline": {
                        "archived_planner_units_min_4_goals": 440268,
                        "archived_planner_units_max_4_goals": 747186,
                    },
                    "breakthrough": {
                        "accuracy": "6/6",
                        "model_calls": 0,
                        "planner_units": 0,
                        "total_ms": 120.5,
                    },
                    "details": {
                        "goals": [
                            {
                                "key": "W1",
                                "category": "separable",
                                "files": ["crates/swarm-queue/src/toml_lite.rs", "crates/swarm-queue/src/sha256.rs"],
                                "task_count": 2,
                                "expected_tasks": 2,
                                "correct": True,
                                "elapsed_ms": 20.0,
                                "model_calls": 0,
                            }
                        ]
                    },
                    "checks": [pb.make_check("c4", True, "ok")],
                },
                {
                    "id": "exp5",
                    "title": "Differential disagreement oracle (swarm verify --compare)",
                    "passed": True,
                    "wall_s": 1.0,
                    "baseline": {"normal_agreements": 5, "normal_probes": 5, "normal_disagreements": 0},
                    "breakthrough": {
                        "flagged_input": "-9223372036854775808",
                        "bug_exit": 1,
                        "fix_exit": 0,
                    },
                    "details": {},
                    "checks": [pb.make_check("c5", True, "ok")],
                },
                {
                    "id": "exp6",
                    "title": "Learned mutant-to-test causal sensitivity graph (sensitivity.tsv)",
                    "passed": True,
                    "wall_s": 2.0,
                    "baseline": {"initial_sensitivity_edges": 0},
                    "breakthrough": {
                        "sensitivity_edges": 3,
                        "files_mapped": ["billing.py", "shipping.py"],
                        "kill_rate_pct": 100,
                    },
                    "details": {},
                    "checks": [pb.make_check("c6", True, "ok")],
                },
            ],
        }
        md = pb.render_markdown(payload)
        self.assertEqual(md.count("suite result unavailable"), 2)
        self.assertIn("Verified **6/6** offline breakthrough experiments", md)
        self.assertIn("440,268-747,186 units", md)
        self.assertIn("-9223372036854775808", md)
        self.assertIn("`trailing_comma`", md)
        self.assertIn("`W1`", md)
        self.assertIn("## Scope and limits", md)


if __name__ == "__main__":
    unittest.main()
