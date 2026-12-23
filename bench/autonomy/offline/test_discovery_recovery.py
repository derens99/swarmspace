"""Resume frozen repository campaigns with no providers or real workers."""

from contextlib import contextmanager
import fcntl
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest


DRIVER = Path(__file__).resolve().parents[3] / "scripts/discover-repo.sh"
COMMIT = "a" * 40
SCOUT_1 = "b" * 40
SCOUT_2 = "c" * 40
RANK_1 = "d" * 40
RANK_2 = "e" * 40


class DiscoveryRecoveryTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = root = Path(tmp.name) / "private-run"
        root.mkdir()
        for directory in ("config", "state", "source", "cycle-1", "bin"):
            (root / directory).mkdir()
        shutil.copyfile(DRIVER, root / "driver.sh")
        (root / "initialized").touch()
        (root / "config/driver-v2").touch()
        config = {
            "mode": "--audit", "cycles": "2", "start": "1", "initial": COMMIT,
            "source_repo": root / "source", "runner": root / "bin/codex", "deadline": "1",
        }
        for name, value in config.items():
            (root / "config" / name).write_text(f"{value}\n")
        (root / "cycle-1/base").write_text(COMMIT + "\n")
        (root / "cycle-1/result").write_text("empty\n")
        (root / "cycle-1/evidence").write_text("completed prefix\n")
        self.env = dict(
            os.environ, FAKE_ROOT=str(root), HOME=tmp.name, SWARM_HOME=str(root / "state"),
            PATH=str(root / "bin") + os.pathsep + os.environ["PATH"],
            UV_CACHE_DIR=str(root / "uv-cache"), UV_PYTHON=sys.executable,
        )
        self.cmd = ["sh", str(DRIVER), "--resume", str(root), "--minutes"]
        self.stub("bin/git", f'''
            [ "$1" = rev-parse ] || exit 2
            shift
            [ "${{1-}}" != --verify ] || shift
            case "$1" in
                HEAD|"HEAD^{{commit}}") echo {COMMIT} ;;
                refs/heads/codex/cycle-2-1-scouts*)
                    if [ "${{WRONG_BRANCH-}}" = yes ]; then echo {SCOUT_2}; else echo {SCOUT_1}; fi ;;
                refs/heads/codex/cycle-2-2-scouts*) echo {SCOUT_2} ;;
                refs/heads/codex/cycle-2-1-rank*) echo {RANK_1} ;;
                refs/heads/codex/cycle-2-2-rank*) echo {RANK_2} ;;
                *) exit 1 ;;
            esac
        ''')
        self.stub("bin/codex", "exit 99")
        self.stub("bin/cargo", "exit 99")
        self.stub("discover", """
            case $3 in
                prepare)
                    echo "prepare $4" >> "$FAKE_ROOT/calls"
                    echo task > "$2/tasks/task.md" ;;
                collect)
                    echo "collect $4 $5" >> "$FAKE_ROOT/calls"
                    if [ "${WITH_RANK-}" = yes ]; then echo triage > "$2/triage.md"; fi ;;
                approve)
                    if [ "${BLOCK_APPROVE-}" = yes ]; then
                        block_stage
                    fi
                    echo "approve $4 $5" >> "$FAKE_ROOT/calls" ;;
                *) exit 2 ;;
            esac
        """)
        self.stub("swarm", """
            case $1 in
                plan) echo plan >> "$FAKE_ROOT/calls" ;;
                run)
                    echo "$3" >> "$FAKE_ROOT/calls"
                    mkdir "$4"
                    echo "$3 cost" > "$4/cost"
                    [ "${FAIL_RUN-}" != yes ] || exit 1
                    case "$3:${BLOCK_STAGE-}" in
                        *-scouts:scouts|*-rank:rank)
                            block_stage ;;
                    esac ;;
                *) exit 2 ;;
            esac
        """)

    def stub(self, name, script):
        path = self.root / name
        path.write_text("""#!/bin/sh
set -eu
block_stage() {
    touch "$FAKE_ROOT/ready"
    retries=1000
    while [ ! -f "$FAKE_ROOT/release" ]; do
        if [ -f "$FAKE_ROOT/abort" ]; then kill -KILL "$$"; fi
        retries=$((retries-1))
        [ "$retries" -gt 0 ] || exit 1
        sleep 0.02
    done
}
""" + script + "\n")
        path.chmod(0o700)

    def resume(self, **env):
        return subprocess.run(self.cmd + ["7"], env=dict(self.env, **env), text=True,
                              capture_output=True, timeout=10)

    def wait_for(self, predicate, description):
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if predicate():
                return
            time.sleep(0.02)
        self.fail("timed out waiting for " + description)

    def calls(self):
        path = self.root / "calls"
        return path.read_text().splitlines() if path.exists() else []

    @contextmanager
    def blocked_stage(self, **env):
        # A pipe inherited by the whole cycle reaches EOF after the last
        # descendant exits, even if the launcher died first. No ps access
        # or process-table polling is needed inside a sandboxed gate.
        reader, writer = os.pipe()
        with os.fdopen(reader, "rb") as done:
            try:
                inherited = fcntl.fcntl(writer, fcntl.F_DUPFD_CLOEXEC, 10)
            finally:
                os.close(writer)
            try:
                process = subprocess.Popen(
                    self.cmd + ["5"], env=dict(self.env, **env), start_new_session=True,
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, pass_fds=(inherited,),
                )
            finally:
                os.close(inherited)
            self.assertNotEqual(process.pid, os.getpgrp())
            try:
                self.wait_for((self.root / "ready").exists, "blocked stage")
                yield process, done
            finally:
                # Sandbox policies can restrict signaling grandchildren.
                # Stop the launcher first, then let the blocked stub kill itself.
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=5)
                (self.root / "abort").touch()
                self.wait_for_exit(done)

    def wait_for_exit(self, done):
        self.assertTrue(select.select([done], [], [], 10)[0], "stage did not exit")
        self.assertEqual(done.read(1), b"")

    def assert_completed(self, result):
        self.assertEqual((self.root / "cycle-1/evidence").read_text(), "completed prefix\n")
        self.assertEqual((self.root / "cycle-1/result").read_text(), "empty\n")
        self.assertEqual((self.root / "cycle-2/result").read_text(), result + "\n")
        self.assertEqual((self.root / "cycles.tsv").read_text(),
                         f"1\t{COMMIT}\tempty\n2\t{COMMIT}\t{result}\n")

    def assert_idempotent(self, **env):
        calls = self.calls()
        result = self.resume(**env)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.calls(), calls)

    def test_killed_launcher_keeps_run_active_until_foreground_exits(self):
        with self.blocked_stage(BLOCK_STAGE="scouts") as (launcher, done):
            files = ["config/deadline", "cycles.tsv", "cycle-2/scouts/cost", "calls"]
            saved = {name: (self.root / name).read_bytes() for name in files}
            launcher.kill()
            self.assertEqual(launcher.wait(timeout=5), -signal.SIGKILL)
            active = self.resume()
            self.assertNotEqual(active.returncode, 0, active.stderr)
            self.assertIn("already active", active.stderr)
            for name, content in saved.items():
                self.assertEqual((self.root / name).read_bytes(), content, name)
            self.assertFalse((self.root / "cycle-2-attempt-1").exists())
            (self.root / "release").touch()
            self.wait_for_exit(done)
        result = self.resume()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_completed("empty")
        self.assertEqual((self.root / "cycle-2-attempt-1/scouts/cost").read_text(),
                         "codex/cycle-2-1-scouts cost\n")
        self.assertEqual(self.calls(), ["prepare 3", "plan", "codex/cycle-2-1-scouts",
                                      f"collect {COMMIT} {SCOUT_1}", "prepare 3",
                                      f"collect {COMMIT} {SCOUT_1}"])
        self.assert_idempotent()

    def test_archive_without_cycle_directory_advances_attempt(self):
        archive = self.root / "cycle-2-attempt-1/scouts"
        archive.mkdir(parents=True)
        (archive / "cost").write_text("original cost\n")
        (self.root / "cycle-2-scouts.checkpoint.tmp").write_text(f"{COMMIT} 1 {SCOUT_1}\n")
        result = self.resume()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_completed("empty")
        self.assertEqual((archive / "cost").read_text(), "original cost\n")
        self.assertEqual(self.calls(), ["prepare 3", "plan", "codex/cycle-2-2-scouts",
                                      f"collect {COMMIT} {SCOUT_2}"])
        self.assert_idempotent()

    def test_checkpoint_interrupted_rank_retries_only_rank(self):
        with self.blocked_stage(WITH_RANK="yes", BLOCK_STAGE="rank"):
            self.assertTrue((self.root / "cycle-2-scouts.checkpoint").exists())
        self.assertEqual((self.root / "cycle-2-scouts.checkpoint").read_text(),
                         f"{COMMIT} 1 {SCOUT_1}\n")
        result = self.resume(WITH_RANK="yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_completed("declined")
        self.assertEqual(self.calls(), [
            "prepare 3", "plan", "codex/cycle-2-1-scouts", f"collect {COMMIT} {SCOUT_1}",
            "plan", "codex/cycle-2-1-rank", "prepare 3", f"collect {COMMIT} {SCOUT_1}",
            "plan", "codex/cycle-2-2-rank", f"approve {COMMIT} {RANK_2}",
        ])
        self.assertEqual((self.root / "cycle-2-scouts.checkpoint").read_text(),
                         f"{COMMIT} 1 {SCOUT_1}\n")
        self.assertEqual((self.root / "cycle-2-rank.checkpoint").read_text(),
                         f"{COMMIT} 2 {RANK_2} {SCOUT_1}\n")
        for stage in ("scouts", "rank"):
            self.assertEqual((self.root / f"cycle-2-attempt-1/{stage}/cost").read_text(),
                             f"codex/cycle-2-1-{stage} cost\n")
        self.assert_idempotent(WITH_RANK="yes")

    def test_checkpoint_after_rank_replays_collect_and_approve(self):
        with self.blocked_stage(WITH_RANK="yes", BLOCK_APPROVE="yes"):
            self.assertTrue((self.root / "cycle-2-rank.checkpoint").exists())
        self.assertEqual((self.root / "cycle-2-rank.checkpoint").read_text(),
                         f"{COMMIT} 1 {RANK_1} {SCOUT_1}\n")
        result = self.resume(WITH_RANK="yes")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assert_completed("declined")
        self.assertEqual(self.calls(), [
            "prepare 3", "plan", "codex/cycle-2-1-scouts", f"collect {COMMIT} {SCOUT_1}",
            "plan", "codex/cycle-2-1-rank", "prepare 3", f"collect {COMMIT} {SCOUT_1}",
            f"approve {COMMIT} {RANK_1}",
        ])
        self.assertEqual((self.root / "cycle-2-rank.checkpoint").read_text(),
                         f"{COMMIT} 1 {RANK_1} {SCOUT_1}\n")
        for stage in ("scouts", "rank"):
            self.assertEqual((self.root / f"cycle-2-attempt-1/{stage}/cost").read_text(),
                             f"codex/cycle-2-1-{stage} cost\n")
        self.assert_idempotent(WITH_RANK="yes")

    def assert_bad_checkpoint(self, value, **env):
        checkpoint = self.root / "cycle-2-scouts.checkpoint"
        checkpoint.write_text(value)
        result = self.resume(**env)
        self.assertNotEqual(result.returncode, 0, result.stderr)
        self.assertIn("checkpoint", result.stderr)
        self.assert_completed("blocked")
        self.assertFalse(any(call == "plan" or call.startswith("codex/cycle-")
                             for call in self.calls()), self.calls())
        self.assertEqual(checkpoint.read_text(), value)
        self.assertEqual((self.root / "cycle-1/evidence").read_text(), "completed prefix\n")

    def test_checkpoint_malformed_fails_without_spending(self):
        self.assert_bad_checkpoint("malformed\n")

    def test_checkpoint_wrong_branch_fails_without_spending(self):
        self.assert_bad_checkpoint(f"{COMMIT} 1 {SCOUT_1}\n", WRONG_BRANCH="yes")

    def test_checkpoint_mismatched_ranking_cannot_approve_other_findings(self):
        (self.root / "cycle-2-rank.checkpoint").write_text(f"{COMMIT} 1 {RANK_1} {SCOUT_2}\n")
        self.assert_bad_checkpoint(f"{COMMIT} 1 {SCOUT_1}\n", WITH_RANK="yes")
        self.assertEqual(self.calls(), ["prepare 3", f"collect {COMMIT} {SCOUT_1}"])

    def test_checkpoint_from_another_base_fails_without_spending(self):
        self.assert_bad_checkpoint(f"{SCOUT_2} 1 {SCOUT_1}\n")

    def test_checkpoint_requires_successful_dispatch_even_if_branch_exists(self):
        result = self.resume(FAIL_RUN="yes")
        self.assertNotEqual(result.returncode, 0)
        self.assert_completed("blocked")
        self.assertEqual(self.calls(), ["prepare 3", "plan", "codex/cycle-2-1-scouts"])
        self.assertFalse((self.root / "cycle-2-scouts.checkpoint").exists())

    def test_checkpoint_ranking_without_investigation_fails_without_spending(self):
        (self.root / "cycle-2-rank.checkpoint").write_text(f"{COMMIT} 1 {RANK_1} {SCOUT_1}\n")
        result = self.resume(WITH_RANK="yes")
        self.assertNotEqual(result.returncode, 0)
        self.assert_completed("blocked")
        self.assertIn("rank checkpoint", result.stderr)
        self.assertEqual(self.calls(), ["prepare 3"])
