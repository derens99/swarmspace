#!/usr/bin/env python3
"""Exclusive-lock slow-gate synthetic benchmark (v0.1 serial vs v0.2 tiered train).

Simulates a Swift/Xcode-style multi-module Swift/Xcode repository whose build
and test gate (`scripts/verify`) acquires a machine-wide exclusive `flock(2)`
lock, distinguishes `fast` vs `full` tiers, writes Swarm JSONL test manifests
(`SWARM_TEST_MANIFEST`), and rewards persistent warm `SWARM_DERIVED_DATA` slots
while penalizing cold builds.

Runs a staggered 8-task workload containing:
  - 7 clean feature tasks (each adding code + a unit test)
  - 1 intentionally broken task (to measure isolation & quarantine cost)
  - 1 concurrent outside commit landing on `main` mid-run
  - 1 unrelated dirty tracked file + 1 untracked scratch file in the primary checkout

Compares two integration arms:
  - `serial-v01` (Arm A): Serial v0.1-style `--land --cold-gate` (no warm slot,
    no trains, full gate on every commit, new output branch).
  - `v02-tiered-train` (Arm B): v0.2 `swarm calibrate` + tiered `--train` +
    persistent warm `gate/` slot + build broker + `ProtectMode::Identity` +
    `ff-clean` worktree-safe moving-`main` publication.

Examples:
  python3 bench/protocols/exclusive_train_bench.py --quick --swarm-bin target/release/swarm
  python3 bench/protocols/exclusive_train_bench.py --realistic --swarm-bin target/release/swarm \\
      --work /tmp/excl-bench --out /tmp/excl-results

Pure Python 3.8+ standard library + Git. No external dependencies, no network.
"""

import argparse
import hashlib
import json
import os
import pathlib
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time

ARM_SERIAL = "serial-v01"
ARM_V02 = "v02-tiered-train"
ALL_ARMS = [ARM_SERIAL, ARM_V02]
MARKER = ".exclusive-train-bench"

GIT = [
    "git",
    "-c",
    "user.name=Swarmspace",
    "-c",
    "user.email=swarmspace@localhost",
    "-c",
    "commit.gpgsign=false",
    "-c",
    "core.hooksPath=/dev/null",
]

PRESETS = {
    # Tuned to finish both arms + calibration + verification in <45s for CI.
    "quick": {
        "fast_secs": 0.25,
        "full_secs": 1.00,
        "cold_penalty_secs": 0.50,
        "worker_stagger_secs": 0.12,
    },
    # Default CI preset: 2.0s fast / 8.0s full.
    "default": {
        "fast_secs": 2.0,
        "full_secs": 8.0,
        "cold_penalty_secs": 2.0,
        "worker_stagger_secs": 0.40,
    },
    # Realistic Swift/Xcode preset: 15.0s fast / 60.0s full.
    "realistic": {
        "fast_secs": 15.0,
        "full_secs": 60.0,
        "cold_penalty_secs": 30.0,
        "worker_stagger_secs": 2.0,
    },
}

MODULES = [
    ("CoreEngine", "SimClock", "advanceQuarter", "testQuarterRollover", "testClockBounds"),
    ("SalaryCap", "CapCalculator", "remainingCapSpace", "testCapFloor", "testCapCeiling"),
    ("DraftRoom", "DraftBoard", "pickOrderWeight", "testLotteryOdds", "testPickSwap"),
    ("TradeMachine", "TradeValidator", "salariesMatch", "testMatchingWindow", "testHardCapRule"),
    ("PlaybookSim", "DriveEngine", "expectedPoints", "testRedZoneDrive", "testTwoPointRate"),
    ("RosterAI", "DepthChart", "starterSlotOrder", "testStarterSlotOrder", "testInjuryReplacement"),
    ("SeasonSchedule", "ScheduleBuilder", "homeAwayBalance", "testDivisionGames", "testRoadTripCap"),
    ("BoxScoreUI", "ScoreboardFormatter", "formatFinalLine", "testRegulationScore", "testTeamAbbrev"),
]

DIRTY_TRACKED_PATH = "Docs/LocalNotes.md"
DIRTY_BASE_TEXT = "# Local Developer Notes\n\nBaseline notes committed on main.\n"
DIRTY_MODIFIED_TEXT = (
    "# Local Developer Notes\n\n"
    "Baseline notes committed on main.\n"
    "UNCOMMITTED_WIP: keep this local edit intact during ff-clean publish!\n"
)
UNTRACKED_SCRATCH_PATH = "LocalScratch.txt"
UNTRACKED_SCRATCH_TEXT = "local scratch pad - must never be clobbered by swarm\n"
OUTSIDE_COMMIT_PATH = "Docs/OutsideUpdate.md"
OUTSIDE_COMMIT_TEXT = "# Concurrent Outside Hotfix\n\nLanded directly on main mid-run.\n"

BROKEN_TASK_ID = "05-broken-roster"
BROKEN_TEST_ID = "RosterAITests::testStarterSlotOrder"

COLUMNS = [
    "arm",
    "rep",
    "status",
    "wall_s",
    "calibrate_s",
    "median_gate_s",
    "gate_runs",
    "fast_gates",
    "full_gates",
    "failed_gates",
    "isolation_cost_s",
    "warm_hits",
    "cold_misses",
    "lock_contended",
    "lock_wait_s",
    "landed_clean",
    "broken_excluded",
    "outside_preserved",
    "dirty_preserved",
    "published_to_main",
    "full_suite",
    "slots_disk_mb",
]


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def write(path: pathlib.Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text, encoding="utf-8")


def dir_size_bytes(path: pathlib.Path) -> int:
    if not path.exists():
        return 0
    total = 0
    for root, _dirs, files in os.walk(path):
        for name in files:
            fpath = os.path.join(root, name)
            try:
                if not os.path.islink(fpath):
                    total += os.path.getsize(fpath)
            except OSError:
                pass
    return total


def clean_env(swarm_home_parent: pathlib.Path, extra=None):
    """Build an isolated environment pointing HOME and SWARM_HOME into session dir."""
    env = dict(os.environ)
    for key in (
        "SWARM_DERIVED_DATA",
        "SWARM_SPMS_DIR",
        "SWARM_SLOT_DIR",
        "SWARM_CACHE_DIR",
        "SWARM_TEST_MANIFEST",
        "SWARM_RESULT_BUNDLE",
        "SWARM_TIER",
        "SWARM_CHANGED_FILES",
        "SWARM_CHANGED_FILES_FILE",
        "SWARM_CALIBRATE",
        "SWARM_BROKER_SOCK",
        "SWARM_HEAVY_TOKEN_HELD",
        "CARGO_TARGET_DIR",
    ):
        env.pop(key, None)
    fake_home = swarm_home_parent.resolve()
    fake_home.mkdir(parents=True, exist_ok=True)
    env["HOME"] = str(fake_home)
    env["SWARM_HOME"] = str(fake_home / ".swarm")
    if extra:
        env.update(extra)
    return env


def run(command, cwd, env, check=True, timeout=None):
    done = subprocess.run(
        command,
        cwd=cwd,
        env=env,
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if check and done.returncode != 0:
        sys.exit(
            f"{' '.join(map(str, command))} failed (exit {done.returncode}) in {cwd}:\n"
            f"{done.stdout}{done.stderr}"
        )
    return done


# --------------------------------------------------------------------------
# Synthetic Swift/Xcode-style Swift repo & exclusive-lock scripts/verify
# --------------------------------------------------------------------------

VERIFY_SCRIPT_TEMPLATE = r'''#!/usr/bin/env python3
"""Synthetic Swift/Xcode-style verification gate with exclusive machine-wide flock.

Supports:
  ./scripts/verify fast   # narrowed to SWARM_CHANGED_FILES (or first leaf suite)
  ./scripts/verify full   # full 8-module suite

Honors:
  - SWARM_DERIVED_DATA: persistent warm slot cache (warm hit vs cold penalty)
  - SWARM_TEST_MANIFEST: writes Swarm JSONL test manifest (one JSON object/line)
  - SWARM_CHANGED_FILES / SWARM_CHANGED_FILES_FILE: affected module narrowing
  - SWARM_TIER / SWARM_CALIBRATE: phase & tier telemetry tagging
"""

import fcntl
import hashlib
import json
import os
import pathlib
import re
import subprocess
import sys
import time

DEFAULT_LOCK_FILE = __LOCK_FILE__
DEFAULT_EVENTS_FILE = __EVENTS_FILE__
DEFAULT_FAST_SECS = __FAST_SECS__
DEFAULT_FULL_SECS = __FULL_SECS__
DEFAULT_COLD_PENALTY_SECS = __COLD_PENALTY_SECS__
DEFAULT_NOOP_SECS = __NOOP_SECS__
ARTIFACT_BLOB_BYTES = 1024 * 1024  # 1 MiB synthetic DerivedData footprint


def env_float(name: str, default: float) -> float:
    raw = os.environ.get(name, "").strip()
    if not raw:
        return default
    try:
        return float(raw)
    except ValueError:
        return default


def read_changed_files() -> list:
    files = []
    file_path = os.environ.get("SWARM_CHANGED_FILES_FILE", "").strip()
    if file_path and os.path.isfile(file_path):
        try:
            with open(file_path, encoding="utf-8") as fh:
                files.extend(line.strip() for line in fh if line.strip())
        except OSError:
            pass
    if not files:
        raw = os.environ.get("SWARM_CHANGED_FILES", "")
        files.extend(line.strip() for line in raw.splitlines() if line.strip())
    return sorted(set(files))


def compute_content_digest(root: pathlib.Path) -> str:
    h = hashlib.sha256()
    for base in ("Sources", "Tests"):
        base_dir = root / base
        if not base_dir.is_dir():
            continue
        for p in sorted(base_dir.rglob("*.swift")):
            rel = p.relative_to(root).as_posix()
            h.update(rel.encode("utf-8"))
            h.update(b"\0")
            try:
                h.update(p.read_bytes())
            except OSError:
                pass
            h.update(b"\0")
    return h.hexdigest()


def current_git_head(root: pathlib.Path) -> str:
    try:
        out = subprocess.check_output(
            ["git", "rev-parse", "HEAD"], cwd=root, stderr=subprocess.DEVNULL, text=True
        )
        return out.strip()
    except Exception:
        return ""


def discover_modules(root: pathlib.Path) -> list:
    tests_dir = root / "Tests"
    if not tests_dir.is_dir():
        return []
    mods = []
    for entry in sorted(tests_dir.iterdir()):
        if entry.is_dir() and entry.name.endswith("Tests"):
            mods.append(entry.name[: -len("Tests")])
    return mods


def affected_modules(all_modules: list, changed_files: list) -> list:
    if not changed_files:
        # Calibration fast probe or manual invocation without changed files: run 1 leaf module.
        return [all_modules[1]] if len(all_modules) > 1 else all_modules[:1]
    selected = set()
    for rel in changed_files:
        norm = rel.lstrip("./")
        parts = norm.split("/")
        if len(parts) >= 2 and parts[0] == "Sources" and parts[1] in all_modules:
            selected.add(parts[1])
        elif len(parts) >= 2 and parts[0] == "Tests" and parts[1].endswith("Tests"):
            mod = parts[1][: -len("Tests")]
            if mod in all_modules:
                selected.add(mod)
    if not selected:
        # Unknown/shared file changed -> fall back to CoreEngine or first module.
        return [all_modules[0]] if all_modules else []
    return [m for m in all_modules if m in selected]


def collect_source_symbols(root: pathlib.Path, modules: list):
    funcs = set()
    broken_tests = set()
    broken_modules = set()
    for mod in modules:
        src_dir = root / "Sources" / mod
        if not src_dir.is_dir():
            continue
        for swift in sorted(src_dir.rglob("*.swift")):
            text = swift.read_text(encoding="utf-8", errors="replace")
            for m in re.finditer(r"\bfunc\s+([A-Za-z_][A-Za-z0-9_]*)\s*\(", text):
                funcs.add(m.group(1))
            for m in re.finditer(r"BROKEN_TEST:\s*([A-Za-z0-9_.:-]+)", text):
                broken_tests.add(m.group(1).strip())
            if "BROKEN_BUILD_ERROR" in text:
                broken_modules.add(mod)
    return funcs, broken_tests, broken_modules


def evaluate_suites(root: pathlib.Path, selected_modules: list, all_modules: list):
    funcs, broken_tests, broken_modules = collect_source_symbols(root, all_modules)
    records = []
    failed_ids = []
    for mod in selected_modules:
        suite_name = f"{mod}Tests"
        suite_dir = root / "Tests" / suite_name
        if not suite_dir.is_dir():
            continue
        for swift in sorted(suite_dir.rglob("*.swift")):
            rel_file = swift.relative_to(root).as_posix()
            text = swift.read_text(encoding="utf-8", errors="replace")
            required_funcs = re.findall(r"REQUIRE_FUNC:\s*([A-Za-z_][A-Za-z0-9_]*)", text)
            missing_req = [f for f in required_funcs if f not in funcs]
            local_broken = set(re.findall(r"BROKEN_TEST:\s*([A-Za-z0-9_.:-]+)", text))
            test_funcs = re.findall(r"\bfunc\s+(test[A-Za-z0-9_]*)\s*\(", text)
            for tf in test_funcs:
                tid = f"{suite_name}::{tf}"
                fail = (
                    mod in broken_modules
                    or tid in broken_tests
                    or tid in local_broken
                    or bool(missing_req)
                    or "ASSERT_FAIL" in text
                )
                outcome = "fail" if fail else "pass"
                if fail:
                    failed_ids.append(tid)
                records.append(
                    {
                        "id": tid,
                        "outcome": outcome,
                        "duration_ms": 12,
                        "file": rel_file,
                    }
                )
    return records, failed_ids


def write_manifest(records: list) -> bool:
    manifest_path = os.environ.get("SWARM_TEST_MANIFEST", "").strip()
    if not manifest_path:
        return False
    p = pathlib.Path(manifest_path)
    p.parent.mkdir(parents=True, exist_ok=True)
    lines = [json.dumps(rec, separators=(",", ":")) for rec in records]
    p.write_text("\n".join(lines) + ("\n" if lines else ""), encoding="utf-8")
    return True


def append_event(events_path: pathlib.Path, event: dict) -> None:
    try:
        events_path.parent.mkdir(parents=True, exist_ok=True)
        payload = (json.dumps(event, separators=(",", ":")) + "\n").encode("utf-8")
        fd = os.open(str(events_path), os.O_CREAT | os.O_WRONLY | os.O_APPEND, 0o644)
        try:
            os.write(fd, payload)
        finally:
            os.close(fd)
    except OSError:
        pass


def main() -> int:
    root = pathlib.Path(__file__).resolve().parent.parent
    mode = sys.argv[1] if len(sys.argv) > 1 else "full"
    if mode not in ("fast", "full"):
        print(f"scripts/verify: unknown mode {mode!r} (expected fast or full)", file=sys.stderr)
        return 2

    lock_file = pathlib.Path(os.environ.get("BENCH_LOCK_FILE", DEFAULT_LOCK_FILE))
    events_file = pathlib.Path(os.environ.get("BENCH_EVENTS_FILE", DEFAULT_EVENTS_FILE))
    fast_secs = env_float("BENCH_FAST_SECS", DEFAULT_FAST_SECS)
    full_secs = env_float("BENCH_FULL_SECS", DEFAULT_FULL_SECS)
    cold_penalty_secs = env_float("BENCH_COLD_PENALTY_SECS", DEFAULT_COLD_PENALTY_SECS)
    noop_secs = env_float("BENCH_NOOP_SECS", DEFAULT_NOOP_SECS)

    if os.environ.get("SWARM_CALIBRATE") == "1":
        phase = "calibrate"
    elif os.environ.get("BENCH_VERIFY_PHASE"):
        phase = os.environ["BENCH_VERIFY_PHASE"]
    else:
        phase = "run"

    lock_file.parent.mkdir(parents=True, exist_ok=True)
    t_enter = time.time()
    mono_enter = time.monotonic()

    lock_contended = False
    lock_wait_s = 0.0
    lock_fd = os.open(str(lock_file), os.O_CREAT | os.O_RDWR, 0o644)
    try:
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            lock_contended = True
            wait_start = time.monotonic()
            fcntl.flock(lock_fd, fcntl.LOCK_EX)
            lock_wait_s = time.monotonic() - wait_start

        ts_start = time.time()
        work_start = time.monotonic()

        # Check SWARM_DERIVED_DATA warm slot hit vs cold build penalty.
        derived_raw = os.environ.get("SWARM_DERIVED_DATA", "").strip()
        warm_hit = False
        noop = False
        digest = compute_content_digest(root)

        if derived_raw:
            derived = pathlib.Path(derived_raw)
            stamp = derived / "warm.stamp"
            tree_file = derived / (
                "last_fast_tree_hash" if mode == "fast" else "last_full_tree_hash"
            )
            if stamp.is_file():
                warm_hit = True
                prev_digest = tree_file.read_text(encoding="utf-8").strip() if tree_file.is_file() else ""
                if mode == "full" and prev_digest == digest:
                    noop = True
                try:
                    with open(derived / "hits.log", "a", encoding="utf-8") as fh:
                        fh.write(f"{ts_start:.3f}\t{mode}\t{phase}\t{digest[:12]}\n")
                except OSError:
                    pass
            else:
                derived.mkdir(parents=True, exist_ok=True)
                stamp.write_text(f"warmed_at={ts_start:.3f}\n", encoding="utf-8")
                blob = derived / "BuildCache.bin"
                if not blob.is_file():
                    blob.write_bytes(b"\x5a" * ARTIFACT_BLOB_BYTES)
            tree_file.write_text(digest + "\n", encoding="utf-8")

        # Simulated exclusive build + test time.
        if mode == "fast":
            sleep_s = fast_secs + (0.0 if warm_hit else cold_penalty_secs * 0.5)
        else:
            if noop:
                sleep_s = noop_secs
            elif warm_hit:
                sleep_s = full_secs
            else:
                sleep_s = full_secs + cold_penalty_secs

        if sleep_s > 0:
            time.sleep(sleep_s)

        all_modules = discover_modules(root)
        changed = read_changed_files()
        selected = all_modules if mode == "full" else affected_modules(all_modules, changed)
        records, failed_ids = evaluate_suites(root, selected, all_modules)
        manifest_written = write_manifest(records)
        passed = len(records) > 0 and len(failed_ids) == 0

        for rec in records:
            status_word = "passed" if rec["outcome"] == "pass" else "failed"
            print(f"Test Case '{rec['id']}' {status_word} ({rec['duration_ms'] / 1000.0:.3f} seconds).")

        ts_end = time.time()
        elapsed_s = time.monotonic() - work_start
        total_s = time.monotonic() - mono_enter

        append_event(
            events_file,
            {
                "phase": phase,
                "mode": mode,
                "tier": os.environ.get("SWARM_TIER", ""),
                "pid": os.getpid(),
                "ts_enter": round(t_enter, 4),
                "ts_start": round(ts_start, 4),
                "ts_end": round(ts_end, 4),
                "elapsed_s": round(elapsed_s, 4),
                "total_s": round(total_s, 4),
                "lock_contended": lock_contended,
                "lock_wait_s": round(lock_wait_s, 4),
                "warm_hit": warm_hit,
                "noop": noop,
                "derived_dir": derived_raw,
                "tests_run": len(records),
                "tests_failed": len(failed_ids),
                "failed_tests": failed_ids,
                "passed": passed,
                "manifest_written": manifest_written,
                "changed_files": changed,
                "selected_modules": selected,
                "head": current_git_head(root),
            },
        )

        if not passed:
            print(f"FAILED tests: {', '.join(failed_ids)}", file=sys.stderr)
            return 1
        print(
            f"scripts/verify {mode}: {len(records)} test(s) passed "
            f"(warm={warm_hit}, noop={noop}, elapsed={elapsed_s:.2f}s)"
        )
        return 0
    finally:
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_UN)
        finally:
            os.close(lock_fd)


if __name__ == "__main__":
    sys.exit(main())
'''


def generate_repo(
    repo: pathlib.Path,
    lock_file: pathlib.Path,
    events_file: pathlib.Path,
    fast_secs: float,
    full_secs: float,
    cold_penalty_secs: float,
    env: dict,
) -> str:
    """Create a fresh Swift/Xcode-style multi-module Swift repo and return base SHA."""
    if repo.exists():
        if not (repo / MARKER).exists():
            sys.exit(f"{repo} exists and was not created by this harness; refusing to remove it")
        shutil.rmtree(repo)

    write(repo / MARKER, "generated by bench/protocols/exclusive_train_bench.py\n")
    write(
        repo / ".gitignore",
        ".swarm/\n.build/\nDerivedData/\n*.xcresult\n",
    )
    write(
        repo / "SampleApp.xcodeproj" / "project.pbxproj",
        "// !$*UTF8*$!\n{\n\tarchiveVersion = 1;\n\tclasses = {};\n\tobjectVersion = 56;\n\tobjects = {};\n}\n",
    )

    targets = []
    for mod, *_ in MODULES:
        deps = '["CoreEngine"]' if mod != "CoreEngine" else "[]"
        targets.append(f'        .target(name: "{mod}", dependencies: {deps}),')
        targets.append(f'        .testTarget(name: "{mod}Tests", dependencies: ["{mod}"]),')
    write(
        repo / "Package.swift",
        "// swift-tools-version: 5.9\n"
        "import PackageDescription\n\n"
        "let package = Package(\n"
        '    name: "SampleApp",\n'
        "    targets: [\n"
        + "\n".join(targets)
        + "\n    ]\n)\n",
    )

    for mod, cls_name, base_fn, test1, test2 in MODULES:
        write(
            repo / "Sources" / mod / f"{cls_name}.swift",
            f"public struct {cls_name} {{\n"
            f"    public init() {{}}\n"
            f"    public func {base_fn}(_ input: Int) -> Int {{\n"
            f"        return input + 1\n"
            f"    }}\n"
            f"}}\n",
        )
        write(
            repo / "Tests" / f"{mod}Tests" / f"{cls_name}Tests.swift",
            f"import XCTest\n"
            f"@testable import {mod}\n\n"
            f"// REQUIRE_FUNC: {base_fn}\n"
            f"final class {mod}Tests: XCTestCase {{\n"
            f"    func {test1}() {{\n"
            f"        XCTAssertEqual({cls_name}().{base_fn}(1), 2)\n"
            f"    }}\n\n"
            f"    func {test2}() {{\n"
            f"        XCTAssertGreaterThan({cls_name}().{base_fn}(10), 10)\n"
            f"    }}\n"
            f"}}\n",
        )

    write(repo / DIRTY_TRACKED_PATH, DIRTY_BASE_TEXT)

    noop_secs = round(min(0.15, max(0.05, fast_secs * 0.35)), 4)
    verify_text = (
        VERIFY_SCRIPT_TEMPLATE.replace("__LOCK_FILE__", repr(str(lock_file.resolve())))
        .replace("__EVENTS_FILE__", repr(str(events_file.resolve())))
        .replace("__FAST_SECS__", repr(float(fast_secs)))
        .replace("__FULL_SECS__", repr(float(full_secs)))
        .replace("__COLD_PENALTY_SECS__", repr(float(cold_penalty_secs)))
        .replace("__NOOP_SECS__", repr(float(noop_secs)))
    )
    verify_path = repo / "scripts" / "verify"
    write(verify_path, verify_text)
    verify_path.chmod(0o755)

    run([*GIT, "init", "--quiet", "-b", "main"], repo, env)
    run([*GIT, "add", "--all"], repo, env)
    run([*GIT, "commit", "--quiet", "-m", "initial Swift/Xcode app synthetic fixture"], repo, env)
    return run([*GIT, "rev-parse", "HEAD"], repo, env).stdout.strip()


# --------------------------------------------------------------------------
# Staggered 8-task workload (7 clean + 1 intentionally broken) & mock runner
# --------------------------------------------------------------------------


def task_specs(worker_stagger_secs: float):
    """Return 8 staggered task specs: 7 clean tasks + 1 intentionally broken task."""
    raw = [
        (
            "01-salary-cap",
            "SalaryCap",
            "CapCalculator",
            "computeLuxuryTax",
            "testLuxuryTaxThreshold",
            "Add luxury tax threshold calculation and unit test to SalaryCap.",
            False,
            0.0,
        ),
        (
            "02-draft-room",
            "DraftRoom",
            "DraftBoard",
            "tradeValueScore",
            "testTradeValueCurve",
            "Add draft pick trade-value curve helper and unit test to DraftRoom.",
            False,
            0.5,
        ),
        (
            "03-trade-machine",
            "TradeMachine",
            "TradeValidator",
            "validateStepienRule",
            "testStepienRule",
            "Add Stepien rule validator and unit test to TradeMachine.",
            False,
            1.0,
        ),
        (
            "04-playbook-sim",
            "PlaybookSim",
            "DriveEngine",
            "fourthDownGoRate",
            "testFourthDownDecision",
            "Add fourth-down go-for-it estimator and unit test to PlaybookSim.",
            False,
            1.5,
        ),
        (
            BROKEN_TASK_ID,
            "RosterAI",
            "DepthChart",
            "brokenStarterSort",
            "testBrokenStarterSort",
            "Update DepthChart starter ordering in RosterAI (intentionally broken task).",
            True,
            2.0,
        ),
        (
            "06-season-schedule",
            "SeasonSchedule",
            "ScheduleBuilder",
            "byeWeekSpacing",
            "testByeWeekBalance",
            "Add bye-week spacing helper and unit test to SeasonSchedule.",
            False,
            2.5,
        ),
        (
            "07-box-score-ui",
            "BoxScoreUI",
            "ScoreboardFormatter",
            "formatOvertimeLine",
            "testOvertimeScoreboard",
            "Add overtime scoreboard formatting and unit test to BoxScoreUI.",
            False,
            3.0,
        ),
        (
            "08-core-clock",
            "CoreEngine",
            "SimClock",
            "twoMinuteWarning",
            "testTwoMinuteWarning",
            "Add two-minute warning detector and unit test to CoreEngine.",
            False,
            3.5,
        ),
    ]

    specs = []
    for task_id, mod, cls_name, fn_name, test_name, summary, broken, mult in raw:
        src_rel = f"Sources/{mod}/{cls_name}.swift"
        test_rel = f"Tests/{mod}Tests/{cls_name}Tests.swift"
        if broken:
            src_snippet = (
                f"\n// BROKEN_TEST: {BROKEN_TEST_ID}\n"
                f"public func {fn_name}(_ slots: Int) -> Int {{\n"
                f"    return -1 // deliberate regression for isolation benchmark\n"
                f"}}\n"
            )
            test_snippet = ""
            files = {src_rel: src_snippet}
        else:
            src_snippet = (
                f"\npublic func {fn_name}(_ value: Int) -> Int {{\n"
                f"    return value * 2 + 1\n"
                f"}}\n"
            )
            test_snippet = (
                f"\n// REQUIRE_FUNC: {fn_name}\n"
                f"extension {mod}Tests {{\n"
                f"    func {test_name}() {{\n"
                f"        XCTAssertEqual({fn_name}(4), 9)\n"
                f"    }}\n"
                f"}}\n"
            )
            files = {src_rel: src_snippet, test_rel: test_snippet}

        specs.append(
            {
                "id": task_id,
                "module": mod,
                "summary": summary,
                "broken": broken,
                "delay_s": round(worker_stagger_secs * mult, 4),
                "files": files,
                "new_test_id": None if broken else f"{mod}Tests::{test_name}",
            }
        )
    return specs


MOCK_RUNNER = r'''#!/usr/bin/env python3
"""Offline deterministic mock worker for exclusive_train_bench.py."""

import json
import os
import pathlib
import re
import subprocess
import sys
import time

specs = json.loads(pathlib.Path(__file__).with_name("edits.json").read_text(encoding="utf-8"))
prompt = sys.stdin.read()
match = re.search(r"EXCLUSIVE-TASK-ID:\s*([0-9a-zA-Z_-]+)", prompt)
if not match or match.group(1) not in specs:
    sys.exit("mock_runner: no known EXCLUSIVE-TASK-ID in prompt")

task_id = match.group(1)
spec = specs[task_id]

delay_s = float(spec.get("delay_s", 0.0))
if delay_s > 0:
    time.sleep(delay_s)

for rel_path, snippet in spec["files"].items():
    p = pathlib.Path(rel_path)
    existing = p.read_text(encoding="utf-8")
    if snippet not in existing:
        p.write_text(existing + snippet, encoding="utf-8")

# If `.swarm/land` is installed, land through the queue; stop immediately if the
# gate explicitly rejects a failing/broken change so we don't spin duplicate gates.
if os.path.exists(".swarm/land"):
    for _attempt in range(12):
        done = subprocess.run(["sh", ".swarm/land"], capture_output=True, text=True)
        out = done.stdout + done.stderr
        print(out, flush=True)
        if done.returncode == 0:
            break
        lower = out.lower()
        if (
            "they failed" in lower
            or "protected" in lower
            or "quarantine" in lower
            or "rejected" in lower
        ):
            sys.exit(1)
        if done.returncode != 1:
            sys.exit(done.returncode)
    else:
        sys.exit("mock_runner: exhausted .swarm/land retries")
'''


def generate_tasks(work: pathlib.Path, specs: list):
    tasks_dir = work / "tasks"
    if tasks_dir.exists():
        shutil.rmtree(tasks_dir)
    tasks = []
    edits = {}
    for spec in specs:
        task_path = tasks_dir / f"{spec['id']}.md"
        touched = ", ".join(f"`{name}`" for name in spec["files"])
        write(
            task_path,
            f"{spec['summary']}\n\n"
            f"EXCLUSIVE-TASK-ID: {spec['id']}\n\n"
            f"Edit only {touched}.\n",
        )
        tasks.append(task_path)
        edits[spec["id"]] = spec
    runner_path = work / "runner" / "mock_runner.py"
    write(runner_path, MOCK_RUNNER)
    runner_path.chmod(0o755)
    write(runner_path.with_name("edits.json"), json.dumps(edits, indent=2) + "\n")
    return tasks, runner_path


# --------------------------------------------------------------------------
# Dirty primary checkout + concurrent outside commit injector
# --------------------------------------------------------------------------


def place_dirty_files(repo: pathlib.Path):
    """Add an unrelated dirty tracked edit and an untracked file to primary checkout."""
    dirty_tracked = repo / DIRTY_TRACKED_PATH
    dirty_tracked.write_text(DIRTY_MODIFIED_TEXT, encoding="utf-8")
    untracked = repo / UNTRACKED_SCRATCH_PATH
    untracked.write_text(UNTRACKED_SCRATCH_TEXT, encoding="utf-8")
    return {
        "dirty_tracked_sha256": sha256_bytes(DIRTY_MODIFIED_TEXT.encode("utf-8")),
        "untracked_sha256": sha256_bytes(UNTRACKED_SCRATCH_TEXT.encode("utf-8")),
    }


def land_outside_commit_on_main(repo: pathlib.Path, env: dict) -> str:
    """Atomically advance checked-out `main` with a disjoint outside commit.

    Uses a temporary index file + `git commit-tree` + `git -C repo merge --ff-only`
    so Git's own `index.lock` + `unpack_trees` preserves unrelated dirty files
    (`Docs/LocalNotes.md` and `LocalScratch.txt`) cleanly even if `CasPublisher`
    runs concurrently.
    """
    last_err = ""
    for _attempt in range(10):
        parent = run([*GIT, "rev-parse", "refs/heads/main"], repo, env).stdout.strip()
        blob = subprocess.run(
            [*GIT, "hash-object", "-w", "--stdin"],
            cwd=repo,
            env=env,
            input=OUTSIDE_COMMIT_TEXT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()

        tmp_index = repo / ".git" / f"bench-outside-index-{os.getpid()}-{time.time_ns()}"
        idx_env = dict(env, GIT_INDEX_FILE=str(tmp_index))
        try:
            run([*GIT, "read-tree", f"{parent}^{{tree}}"], repo, idx_env)
            run(
                [
                    *GIT,
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    f"100644,{blob},{OUTSIDE_COMMIT_PATH}",
                ],
                repo,
                idx_env,
            )
            tree = run([*GIT, "write-tree"], repo, idx_env).stdout.strip()
        finally:
            try:
                tmp_index.unlink()
            except OSError:
                pass

        commit = subprocess.run(
            [*GIT, "commit-tree", tree, "-p", parent, "-m", "outside: concurrent hotfix on main"],
            cwd=repo,
            env=env,
            capture_output=True,
            text=True,
            check=True,
        ).stdout.strip()

        merged = run([*GIT, "merge", "--ff-only", "--quiet", commit], repo, env, check=False)
        if merged.returncode == 0:
            return commit
        last_err = merged.stdout + merged.stderr
        time.sleep(0.05)
    raise RuntimeError(f"failed to land outside commit on main: {last_err}")


def start_outside_commit_thread(
    repo: pathlib.Path,
    events_file: pathlib.Path,
    env: dict,
    fallback_delay_s: float,
    stop_event: threading.Event,
):
    """Spawn a thread that lands 1 outside commit on `main` mid-run."""
    result = {"sha": None, "landed": False, "error": None, "at_s": None}
    started = time.monotonic()

    def worker():
        deadline = started + fallback_delay_s
        triggered = False
        while not stop_event.is_set():
            if events_file.is_file():
                try:
                    for line in events_file.read_text(encoding="utf-8").splitlines():
                        if '"phase":"run"' in line:
                            triggered = True
                            break
                except OSError:
                    pass
            if triggered or time.monotonic() >= deadline:
                # Brief pause so swarm workers are mid-flight before outside commit lands.
                stop_event.wait(0.25)
                break
            stop_event.wait(0.05)

        if stop_event.is_set() and not triggered:
            return
        try:
            sha = land_outside_commit_on_main(repo, env)
            result["sha"] = sha
            result["landed"] = True
            result["at_s"] = round(time.monotonic() - started, 3)
        except Exception as exc:
            result["error"] = str(exc)

    thread = threading.Thread(target=worker, daemon=True)
    thread.start()
    return thread, result


# --------------------------------------------------------------------------
# Binary discovery, capability probing, parsing, and verification
# --------------------------------------------------------------------------


def resolve_swarm_bin(explicit) -> str:
    if explicit:
        found = shutil.which(explicit)
        if not found and pathlib.Path(explicit).is_file() and os.access(explicit, os.X_OK):
            found = explicit
        if not found:
            sys.exit(f"swarm binary not found or not executable: {explicit}")
        return os.path.abspath(found)

    repo_root = pathlib.Path(__file__).resolve().parents[2]
    for candidate in (
        repo_root / "target" / "release" / "swarm",
        repo_root / "target" / "debug" / "swarm",
    ):
        if candidate.is_file() and os.access(candidate, os.X_OK):
            return os.path.abspath(str(candidate))
    on_path = shutil.which("swarm")
    if on_path:
        return os.path.abspath(on_path)
    sys.exit(
        "swarm binary not found; pass --swarm-bin <path> or build with "
        "`cargo build --release -p swarm-cli`"
    )


def probe_capabilities(swarm_bin: str, env: dict) -> dict:
    def command_help(command):
        done = run([swarm_bin, command, "--help"], None, env, check=False, timeout=30)
        return done.stdout + "\n" + done.stderr if done.returncode == 0 else ""

    usage = command_help("run")
    flags = set(usage.split())
    return {
        "calibrate": "swarm calibrate" in command_help("calibrate"),
        "train": "--train" in flags,
        "fast_test": "--fast-test" in flags,
        "publish_policy": "--publish-policy" in flags,
        "identity_protect": bool(re.search(r"--protect-mode\s+\S*\bidentity\b", usage)),
        "slots_cmd": "swarm slots" in command_help("slots"),
        "no_slots": "--no-slots" in flags,
        "no_governor": "--no-governor" in flags,
        "max_builds": "--max-builds" in flags,
        "disk_floor_gb": "--disk-floor-gb" in flags,
    }


def parse_verify_events(events_file: pathlib.Path) -> list:
    if not events_file.is_file():
        return []
    events = []
    for line in events_file.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            events.append(json.loads(line))
        except json.JSONDecodeError:
            pass
    return events


def parse_swarm_report(path: pathlib.Path):
    rows, published, header = [], {}, None
    if not path.is_file():
        return rows, published
    for line in path.read_text(encoding="utf-8", errors="replace").splitlines():
        fields = line.split("\t")
        if header is None:
            header = fields
        elif line.startswith("# published"):
            published = dict(f.split("=", 1) for f in fields if "=" in f)
        elif line.startswith("agent-"):
            rows.append(dict(zip(header, fields)))
    return rows, published


def check_working_tree_integrity(repo: pathlib.Path, expected_hashes: dict, env: dict) -> dict:
    dirty_path = repo / DIRTY_TRACKED_PATH
    untracked_path = repo / UNTRACKED_SCRATCH_PATH
    dirty_ok = (
        dirty_path.is_file()
        and sha256_bytes(dirty_path.read_bytes()) == expected_hashes["dirty_tracked_sha256"]
    )
    untracked_ok = (
        untracked_path.is_file()
        and sha256_bytes(untracked_path.read_bytes()) == expected_hashes["untracked_sha256"]
    )
    # Check tracked files in primary checkout for conflict markers or unexpected corruption.
    corrupted = []
    for sub in ("Sources", "Tests"):
        base = repo / sub
        if not base.is_dir():
            continue
        for swift in base.rglob("*.swift"):
            text = swift.read_text(encoding="utf-8", errors="replace")
            if "<<<<<<<" in text or ">>>>>>>" in text:
                corrupted.append(swift.relative_to(repo).as_posix())
    # Verify git status succeeds (index not corrupted).
    status = run([*GIT, "status", "--porcelain"], repo, env, check=False)
    index_ok = status.returncode == 0
    return {
        "dirty_file_preserved": dirty_ok,
        "untracked_file_preserved": untracked_ok,
        "index_healthy": index_ok,
        "corrupted_files": corrupted,
        "zero_corrupted_files": dirty_ok and untracked_ok and index_ok and len(corrupted) == 0,
    }


def list_refs_matching(repo: pathlib.Path, prefix: str, env: dict) -> list:
    out = run([*GIT, "for-each-ref", "--format=%(refname)", prefix], repo, env, check=False)
    if out.returncode != 0:
        return []
    return [line.strip() for line in out.stdout.splitlines() if line.strip()]


def ref_exists(repo: pathlib.Path, ref: str, env: dict) -> bool:
    return run([*GIT, "rev-parse", "--verify", f"{ref}^{{commit}}"], repo, env, check=False).returncode == 0


def is_ancestor(repo: pathlib.Path, ancestor: str, descendant: str, env: dict) -> bool:
    if not ancestor or not descendant:
        return False
    res = run(
        [*GIT, "merge-base", "--is-ancestor", ancestor, descendant],
        repo,
        env,
        check=False,
    )
    return res.returncode == 0


def verify_published_ref(
    repo: pathlib.Path,
    ref_name: str,
    checkout: pathlib.Path,
    specs: list,
    outside_sha,
    log_path: pathlib.Path,
    env: dict,
) -> dict:
    """Clone `ref_name` cleanly and verify all 7 clean tasks, broken exclusion, and full suite."""
    if checkout.exists():
        shutil.rmtree(checkout)
    started = time.monotonic()
    if not ref_exists(repo, ref_name, env):
        write(log_path, f"ref {ref_name} does not exist\n")
        return {
            "ref": ref_name,
            "exists": False,
            "clean_tasks_present": 0,
            "broken_task_excluded": False,
            "outside_commit_preserved": False,
            "full_suite": "fail",
            "tests_passed": 0,
            "verify_s": round(time.monotonic() - started, 3),
        }

    tip_sha = run([*GIT, "rev-parse", f"{ref_name}^{{commit}}"], repo, env).stdout.strip()
    run([*GIT, "clone", "--quiet", "--no-checkout", str(repo), str(checkout)], None, env)
    run([*GIT, "fetch", "--quiet", str(repo), f"{ref_name}:refs/heads/verify-target"], checkout, env)
    run([*GIT, "checkout", "--quiet", "verify-target"], checkout, env)

    clean_specs = [s for s in specs if not s["broken"]]
    broken_specs = [s for s in specs if s["broken"]]

    clean_present = 0
    for s in clean_specs:
        if all(
            (checkout / rel).is_file() and snippet in (checkout / rel).read_text(encoding="utf-8")
            for rel, snippet in s["files"].items()
        ):
            clean_present += 1

    broken_excluded = all(
        all(
            not (checkout / rel).is_file()
            or snippet not in (checkout / rel).read_text(encoding="utf-8")
            for rel, snippet in s["files"].items()
        )
        for s in broken_specs
    )

    outside_preserved = (
        bool(outside_sha)
        and is_ancestor(repo, outside_sha, tip_sha, env)
        and (checkout / OUTSIDE_COMMIT_PATH).is_file()
    )

    verify_manifest = checkout / ".post-verify-manifest.jsonl"
    verify_env = dict(
        env,
        BENCH_VERIFY_PHASE="post_verify",
        BENCH_FAST_SECS="0.0",
        BENCH_FULL_SECS="0.0",
        BENCH_COLD_PENALTY_SECS="0.0",
        BENCH_NOOP_SECS="0.0",
        SWARM_TEST_MANIFEST=str(verify_manifest),
    )
    done = run(["./scripts/verify", "full"], checkout, verify_env, check=False, timeout=120)
    write(log_path, done.stdout + done.stderr)

    tests_passed = 0
    if verify_manifest.is_file():
        for line in verify_manifest.read_text(encoding="utf-8").splitlines():
            if not line.strip():
                continue
            try:
                rec = json.loads(line)
                if rec.get("outcome") == "pass":
                    tests_passed += 1
            except json.JSONDecodeError:
                pass

    expected_min_tests = len(MODULES) * 2 + len(clean_specs)
    suite_ok = (
        done.returncode == 0
        and clean_present == len(clean_specs)
        and broken_excluded
        and tests_passed >= expected_min_tests
    )
    elapsed = time.monotonic() - started
    shutil.rmtree(checkout, ignore_errors=True)
    return {
        "ref": ref_name,
        "tip_sha": tip_sha,
        "exists": True,
        "clean_tasks_present": clean_present,
        "clean_tasks_expected": len(clean_specs),
        "broken_task_excluded": broken_excluded,
        "outside_commit_preserved": outside_preserved,
        "full_suite": "pass" if suite_ok else "fail",
        "tests_passed": tests_passed,
        "tests_expected": expected_min_tests,
        "verify_s": round(elapsed, 3),
    }


def analyze_verify_events(events: list, slot_root: pathlib.Path) -> dict:
    run_events = [e for e in events if e.get("phase") == "run"]
    cal_events = [e for e in events if e.get("phase") == "calibrate"]

    fast_events = [e for e in run_events if e.get("mode") == "fast"]
    full_events = [e for e in run_events if e.get("mode") == "full"]
    failed_events = [e for e in run_events if not e.get("passed", False)]
    noop_events = [e for e in run_events if e.get("noop", False)]
    warm_events = [e for e in run_events if e.get("warm_hit", False)]
    cold_events = [e for e in run_events if not e.get("warm_hit", False)]
    contended = [e for e in run_events if e.get("lock_contended", False)]

    # Check for any concurrent critical-section overlap (should always be 0 under flock).
    intervals = sorted((e.get("ts_start", 0.0), e.get("ts_end", 0.0)) for e in run_events)
    overlaps = 0
    for i in range(1, len(intervals)):
        if intervals[i][0] < intervals[i - 1][1] - 1e-4:
            overlaps += 1

    # Broken-task isolation cost: gate runs that directly failed on the broken task.
    broken_events = [
        e for e in failed_events if BROKEN_TEST_ID in (e.get("failed_tests") or [])
    ]
    isolation_cost_s = sum(float(e.get("elapsed_s", 0.0)) for e in broken_events)

    derived_dirs = sorted(
        {e["derived_dir"] for e in run_events if e.get("derived_dir")}
    )
    manifests_written = sum(1 for e in run_events if e.get("manifest_written"))
    gate_durations = [float(e.get("elapsed_s", 0.0)) for e in run_events]

    # Inspect persistent slots disk footprint.
    slots_bytes = dir_size_bytes(slot_root)
    gate_derived_bytes = 0
    gate_meta_found = False
    gate_warm_stamp_found = False
    if slot_root.is_dir():
        for repo_dir in slot_root.iterdir():
            gate_dir = repo_dir / "gate"
            if gate_dir.is_dir():
                if (gate_dir / "meta.tsv").is_file():
                    gate_meta_found = True
                derived_dir = gate_dir / "derived"
                if (derived_dir / "warm.stamp").is_file():
                    gate_warm_stamp_found = True
                gate_derived_bytes += dir_size_bytes(derived_dir)

    return {
        "calibrate_probes": len(cal_events),
        "gate_runs": len(run_events),
        "fast_gates": len(fast_events),
        "full_gates": len(full_events),
        "failed_gates": len(failed_events),
        "noop_gates": len(noop_events),
        "median_gate_s": round(statistics.median(gate_durations), 3) if gate_durations else None,
        "broken_failed_gates": len(broken_events),
        "isolation_cost_s": round(isolation_cost_s, 3),
        "warm_hits": len(warm_events),
        "cold_misses": len(cold_events),
        "distinct_derived_dirs": derived_dirs,
        "warm_slot_reused": (
            len(warm_events) > 0
            and len(derived_dirs) == 1
            and gate_warm_stamp_found
        ),
        "gate_meta_found": gate_meta_found,
        "gate_warm_stamp_found": gate_warm_stamp_found,
        "manifests_written": manifests_written,
        "lock_contended": len(contended),
        "lock_wait_s": round(sum(float(e.get("lock_wait_s", 0.0)) for e in run_events), 4),
        "concurrent_lock_overlaps": overlaps,
        "overlapping_lock_waits_zero": len(contended) == 0 and overlaps == 0,
        "slots_disk_bytes": slots_bytes,
        "slots_disk_mb": round(slots_bytes / (1024 * 1024), 2),
        "gate_derived_bytes": gate_derived_bytes,
        "gate_derived_mb": round(gate_derived_bytes / (1024 * 1024), 2),
    }


# --------------------------------------------------------------------------
# Arm execution
# --------------------------------------------------------------------------


def run_arm(
    args,
    caps: dict,
    arm: str,
    rep: int,
    session: pathlib.Path,
    specs: list,
    tasks: list,
    runner: pathlib.Path,
) -> dict:
    tag = f"{arm}-rep{rep}"
    arm_work = session / tag
    arm_work.mkdir(parents=True, exist_ok=True)
    arm_out = args.out / arm
    arm_out.mkdir(parents=True, exist_ok=True)

    fake_home = arm_work / "home"
    env = clean_env(fake_home)
    lock_file = arm_work / "exclusive-build.lock"
    events_file = arm_work / "verify_events.jsonl"
    repo = arm_work / "sample-app"

    generate_repo(
        repo=repo,
        lock_file=lock_file,
        events_file=events_file,
        fast_secs=args.fast_secs,
        full_secs=args.full_secs,
        cold_penalty_secs=args.cold_penalty_secs,
        env=env,
    )

    calibrate_s = 0.0
    calibration_json = None

    if arm == ARM_V02:
        # Step 1: `swarm calibrate` pre-warms persistent `gate/` slot and writes `swarm.toml`.
        cal_budget = max(60, int((args.full_secs + args.cold_penalty_secs) * 12))
        cal_cmd = [
            args.swarm_bin,
            "calibrate",
            str(repo),
            "./scripts/verify full",
            "--fast",
            "./scripts/verify fast",
            "--budget",
            str(cal_budget),
            "--json",
        ]
        if args.skip_calibrate_concurrency:
            cal_cmd.append("--skip-concurrency")

        cal_started = time.monotonic()
        cal_done = run(cal_cmd, arm_work, env, check=False, timeout=args.run_timeout)
        calibrate_s = round(time.monotonic() - cal_started, 3)
        write(arm_out / f"rep{rep}-calibrate.log", cal_done.stdout + cal_done.stderr)

        if cal_done.returncode != 0:
            return {
                "arm": arm,
                "rep": rep,
                "status": "failed",
                "reason": f"swarm calibrate exited {cal_done.returncode}",
                "calibrate_s": calibrate_s,
                "wall_s": None,
            }

        try:
            calibration_json = json.loads(cal_done.stdout)
        except json.JSONDecodeError:
            calibration_json = None

        swarm_toml = repo / "swarm.toml"
        if swarm_toml.is_file():
            shutil.copyfile(swarm_toml, arm_out / f"rep{rep}-swarm.toml")
            # Commit generated swarm.toml so primary checkout has only our intentional dirty file.
            run([*GIT, "add", "swarm.toml"], repo, env)
            run(
                [*GIT, "commit", "--quiet", "-m", "chore: commit calibrated swarm.toml"],
                repo,
                env,
            )

    # Step 2: Place unrelated dirty tracked edit & untracked file in primary checkout.
    dirty_hashes = place_dirty_files(repo)

    # Step 3: Build `swarm run` invocation for Arm A vs Arm B.
    run_dir = arm_work / "run"
    test_timeout = max(60, int((args.full_secs + args.cold_penalty_secs) * 6))

    if arm == ARM_SERIAL:
        target_branch = f"bench/{tag}"
        cmd = [
            args.swarm_bin,
            "run",
            str(repo),
            target_branch,
            str(run_dir),
            "./scripts/verify full",
            "--land",
            "--cold-gate",
            "--timeout",
            str(args.run_timeout),
            "--test-timeout",
            str(test_timeout),
        ]
        if caps["no_slots"]:
            cmd.append("--no-slots")
        if caps["no_governor"]:
            cmd.append("--no-governor")
        cmd.extend(map(str, tasks))
        cmd.extend(["--", sys.executable, str(runner)])
    else:
        target_branch = "main"
        cmd = [
            args.swarm_bin,
            "run",
            str(repo),
            target_branch,
            str(run_dir),
            "./scripts/verify full",
            "--train",
            "--fast-test",
            "./scripts/verify fast",
            "--publish-policy",
            "ff-clean",
            "--protect-mode",
            "identity",
            "--timeout",
            str(args.run_timeout),
            "--test-timeout",
            str(test_timeout),
        ]
        if caps["max_builds"]:
            cmd.extend(["--max-builds", "1"])
        if caps["disk_floor_gb"]:
            cmd.extend(["--disk-floor-gb", str(args.disk_floor_gb)])
        cmd.extend(map(str, tasks))
        cmd.extend(["--", sys.executable, str(runner)])

    # Step 4: Start background thread to land 1 concurrent outside commit on `main` mid-run.
    stop_outside = threading.Event()
    outside_fallback = max(1.0, min(args.full_secs, 4.0))
    outside_thread, outside_info = start_outside_commit_thread(
        repo, events_file, env, outside_fallback, stop_outside
    )

    started = time.monotonic()
    timed_out = False
    try:
        done = run(cmd, arm_work, env, check=False, timeout=args.run_timeout)
        output, exit_code = done.stdout + done.stderr, done.returncode
    except subprocess.TimeoutExpired:
        output, exit_code = f"timed out after {args.run_timeout}s\n", -1
        timed_out = True
    wall_s = round(time.monotonic() - started, 3)

    stop_outside.set()
    outside_thread.join(timeout=10.0)
    write(arm_out / f"rep{rep}-run.log", output)

    # Save telemetry artifacts.
    if events_file.is_file():
        shutil.copyfile(events_file, arm_out / f"rep{rep}-verify_events.jsonl")
    results_tsv = run_dir / "results.tsv"
    if results_tsv.is_file():
        shutil.copyfile(results_tsv, arm_out / f"rep{rep}-swarm.tsv")
    swarm_events = run_dir / "events.jsonl"
    if swarm_events.is_file():
        shutil.copyfile(swarm_events, arm_out / f"rep{rep}-events.jsonl")

    if arm == ARM_V02 and caps["slots_cmd"]:
        slots_status = run(
            [args.swarm_bin, "slots", "status", str(repo)], arm_work, env, check=False, timeout=30
        )
        write(arm_out / f"rep{rep}-slots-status.log", slots_status.stdout + slots_status.stderr)

    # Step 5: Verify working-tree integrity, published ref, quarantine refs, and telemetry.
    wt_check = check_working_tree_integrity(repo, dirty_hashes, env)
    _agents, published = parse_swarm_report(results_tsv)
    quarantine_refs = list_refs_matching(repo, "refs/swarm/quarantine/", env)

    published_to_main = False
    if arm == ARM_V02:
        staged_ref = "refs/swarm/staged/main"
        main_ref = "refs/heads/main"
        # Prefer verifying `refs/heads/main` if it advanced with clean work; fall back to staged ref.
        main_verify = verify_published_ref(
            repo,
            main_ref,
            arm_work / "verify-main",
            specs,
            outside_info["sha"],
            arm_out / f"rep{rep}-verify.log",
            env,
        )
        if main_verify["full_suite"] == "pass":
            ver = main_verify
            published_to_main = True
        elif ref_exists(repo, staged_ref, env):
            ver = verify_published_ref(
                repo,
                staged_ref,
                arm_work / "verify-staged",
                specs,
                outside_info["sha"],
                arm_out / f"rep{rep}-verify-staged.log",
                env,
            )
        else:
            ver = main_verify
    else:
        ver = verify_published_ref(
            repo,
            f"refs/heads/{target_branch}",
            arm_work / "verify-branch",
            specs,
            outside_info["sha"],
            arm_out / f"rep{rep}-verify.log",
            env,
        )
        # Arm A publishes to a separate branch; confirm outside commit is intact on `main`.
        main_head = run([*GIT, "rev-parse", "refs/heads/main"], repo, env).stdout.strip()
        ver["outside_commit_on_main"] = (
            bool(outside_info["sha"]) and is_ancestor(repo, outside_info["sha"], main_head, env)
        )

    events = parse_verify_events(events_file)
    slot_root = fake_home / ".swarm" / "slots"
    telemetry = analyze_verify_events(events, slot_root)
    run_dir_mb = round(dir_size_bytes(run_dir) / (1024 * 1024), 2)

    # Success criteria:
    # Note: `swarm run` legitimately exits 1 when 1 intentionally broken task is rejected.
    common_ok = (
        not timed_out
        and ver["full_suite"] == "pass"
        and ver["clean_tasks_present"] == ver["clean_tasks_expected"]
        and ver["broken_task_excluded"]
        and wt_check["zero_corrupted_files"]
        and telemetry["overlapping_lock_waits_zero"]
    )
    if arm == ARM_V02:
        arm_ok = (
            common_ok
            and ver["outside_commit_preserved"]
            and telemetry["warm_slot_reused"]
        )
    else:
        arm_ok = common_ok and ver.get("outside_commit_on_main", False)

    return {
        "arm": arm,
        "rep": rep,
        "status": "ok" if arm_ok else "failed",
        "exit_code": exit_code,
        "wall_s": wall_s,
        "calibrate_s": calibrate_s,
        "median_gate_s": telemetry["median_gate_s"],
        "gate_runs": telemetry["gate_runs"],
        "fast_gates": telemetry["fast_gates"],
        "full_gates": telemetry["full_gates"],
        "failed_gates": telemetry["failed_gates"],
        "isolation_cost_s": telemetry["isolation_cost_s"],
        "broken_failed_gates": telemetry["broken_failed_gates"],
        "warm_hits": telemetry["warm_hits"],
        "cold_misses": telemetry["cold_misses"],
        "warm_slot_reused": telemetry["warm_slot_reused"],
        "distinct_derived_dirs": telemetry["distinct_derived_dirs"],
        "manifests_written": telemetry["manifests_written"],
        "lock_contended": telemetry["lock_contended"],
        "lock_wait_s": telemetry["lock_wait_s"],
        "overlapping_lock_waits_zero": telemetry["overlapping_lock_waits_zero"],
        "landed_clean": ver["clean_tasks_present"],
        "clean_tasks_expected": ver["clean_tasks_expected"],
        "broken_excluded": ver["broken_task_excluded"],
        "quarantine_refs": quarantine_refs,
        "outside_commit_landed": outside_info["landed"],
        "outside_commit_sha": outside_info["sha"],
        "outside_preserved": (
            ver["outside_commit_preserved"]
            if arm == ARM_V02
            else ver.get("outside_commit_on_main", False)
        ),
        "dirty_preserved": wt_check["zero_corrupted_files"],
        "working_tree": wt_check,
        "published_to_main": published_to_main,
        "published_ref": ver["ref"],
        "full_suite": ver["full_suite"],
        "tests_passed": ver["tests_passed"],
        "verify_s": ver["verify_s"],
        "slots_disk_mb": telemetry["slots_disk_mb"],
        "gate_derived_mb": telemetry["gate_derived_mb"],
        "run_dir_disk_mb": run_dir_mb,
        "swarm_published": published,
        "calibration": calibration_json,
    }


# --------------------------------------------------------------------------
# Reporting (TSV, JSON, Markdown)
# --------------------------------------------------------------------------


def median_val(rows: list, key: str):
    vals = [r[key] for r in rows if r.get(key) is not None]
    return round(statistics.median(vals), 3) if vals else None


def summarize_arm(arm: str, rows: list) -> dict:
    return {
        "arm": arm,
        "status": "ok" if rows and all(r["status"] == "ok" for r in rows) else "failed",
        "runs": len(rows),
        "wall_s": median_val(rows, "wall_s"),
        "calibrate_s": median_val(rows, "calibrate_s"),
        "median_gate_s": median_val(rows, "median_gate_s"),
        "gate_runs": sum(r.get("gate_runs") or 0 for r in rows),
        "fast_gates": sum(r.get("fast_gates") or 0 for r in rows),
        "full_gates": sum(r.get("full_gates") or 0 for r in rows),
        "failed_gates": sum(r.get("failed_gates") or 0 for r in rows),
        "isolation_cost_s": median_val(rows, "isolation_cost_s"),
        "warm_hits": sum(r.get("warm_hits") or 0 for r in rows),
        "cold_misses": sum(r.get("cold_misses") or 0 for r in rows),
        "warm_slot_reused": all(r.get("warm_slot_reused", False) for r in rows),
        "lock_contended": sum(r.get("lock_contended") or 0 for r in rows),
        "lock_wait_s": round(sum(r.get("lock_wait_s") or 0.0 for r in rows), 4),
        "overlapping_lock_waits_zero": all(
            r.get("overlapping_lock_waits_zero", False) for r in rows
        ),
        "zero_corrupted_files": all(r.get("dirty_preserved", False) for r in rows),
        "broken_excluded": all(r.get("broken_excluded", False) for r in rows),
        "outside_preserved": all(r.get("outside_preserved", False) for r in rows),
        "published_to_main": all(r.get("published_to_main", False) for r in rows),
        "full_suite_pass": f"{sum(r.get('full_suite') == 'pass' for r in rows)}/{len(rows)}",
        "slots_disk_mb": median_val(rows, "slots_disk_mb"),
        "gate_derived_mb": median_val(rows, "gate_derived_mb"),
        "run_dir_disk_mb": median_val(rows, "run_dir_disk_mb"),
    }


def cell(val) -> str:
    if val is None:
        return "-"
    if isinstance(val, bool):
        return "yes" if val else "no"
    return str(val)


def write_tsv(path: pathlib.Path, rows: list) -> None:
    lines = ["\t".join(COLUMNS)]
    for row in rows:
        lines.append("\t".join(cell(row.get(col)) for col in COLUMNS))
    write(path, "\n".join(lines) + "\n")


def write_summary(out: pathlib.Path, config: dict, summaries: list, detailed_rows: dict, as_json: bool) -> None:
    baseline_wall = next(
        (s.get("wall_s") for s in summaries if s["arm"] == ARM_SERIAL and s["status"] == "ok"),
        None,
    )
    for s in summaries:
        ok = s["status"] == "ok" and baseline_wall and s.get("wall_s")
        s["speedup_vs_serial_v01"] = round(baseline_wall / s["wall_s"], 2) if ok else None
        if ok and s.get("calibrate_s"):
            total = s["wall_s"] + s["calibrate_s"]
            s["speedup_incl_calibrate"] = round(baseline_wall / total, 2) if total > 0 else None
        else:
            s["speedup_incl_calibrate"] = s["speedup_vs_serial_v01"]
        write(out / s["arm"] / "summary.json", json.dumps(s, indent=2) + "\n")

    payload = {
        "config": config,
        "arms": summaries,
        "runs": detailed_rows,
    }
    write(out / "summary.json", json.dumps(payload, indent=2) + "\n")

    columns = [
        ("Arm", "arm"),
        ("Status", "status"),
        ("Wall s", "wall_s"),
        ("Calibrate s", "calibrate_s"),
        ("Gates (fast/full)", "_gates_fmt"),
        ("Isolation s", "isolation_cost_s"),
        ("Warm hits", "warm_hits"),
        ("Lock waits", "lock_contended"),
        ("Dirty ok", "zero_corrupted_files"),
        ("Main pub", "published_to_main"),
        ("Slots MB", "slots_disk_mb"),
        ("Full suite", "full_suite_pass"),
        ("Speedup", "speedup_vs_serial_v01"),
    ]

    lines = [
        "# Exclusive-lock slow-gate benchmark",
        "",
        f"Preset: `{config['preset']}` ({config['reps']} rep(s), "
        f"`fast={config['fast_secs']}s`, `full={config['full_secs']}s`, "
        f"`cold_penalty={config['cold_penalty_secs']}s`, "
        f"8 tasks = 7 clean + 1 broken + concurrent outside commit + dirty primary checkout).",
        "",
        "| " + " | ".join(title for title, _ in columns) + " |",
        "|" + " --- |" * len(columns),
    ]
    for s in summaries:
        view = dict(s)
        if s["status"] == "skipped":
            view["_gates_fmt"] = "-"
        else:
            view["_gates_fmt"] = (
                f"{s.get('gate_runs', 0)} ({s.get('fast_gates', 0)}/{s.get('full_gates', 0)})"
            )
        lines.append("| " + " | ".join(cell(view.get(key)) for _, key in columns) + " |")

    for s in summaries:
        if s.get("reason"):
            lines.append(f"\n- **{s['arm']}**: {s['reason']}")

    md_text = "\n".join(lines) + "\n"
    write(out / "summary.md", md_text)
    if as_json:
        print(json.dumps(payload, indent=2))
    else:
        print(md_text)


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    mode_group = parser.add_mutually_exclusive_group()
    mode_group.add_argument(
        "--quick",
        action="store_true",
        help="Quick automated verification mode (<45s total: fast=0.25s, full=1.0s, cold=0.5s)",
    )
    mode_group.add_argument(
        "--realistic",
        action="store_true",
        help="Realistic Swift/Xcode app/Xcode mode (fast=15s, full=60s, cold=30s)",
    )
    parser.add_argument(
        "--swarm-bin",
        "--swarm",
        dest="swarm_bin",
        default=None,
        help="Path to compiled swarm binary (auto-detected if omitted)",
    )
    parser.add_argument(
        "--work",
        type=pathlib.Path,
        default=None,
        help="Scratch directory for generated repos & slots (defaults to a temp dir)",
    )
    parser.add_argument(
        "--out",
        type=pathlib.Path,
        default=None,
        help="Results output directory for summary.json, summary.md, and logs",
    )
    parser.add_argument("--reps", type=int, default=1, help="Repetitions per arm (default: 1)")
    parser.add_argument(
        "--arms",
        nargs="+",
        default=list(ALL_ARMS),
        help=f"Arms to run (space- or comma-separated): {', '.join(ALL_ARMS)}",
    )
    parser.add_argument(
        "--fast-secs",
        type=float,
        default=None,
        help="Override scripts/verify fast sleep duration in seconds",
    )
    parser.add_argument(
        "--full-secs",
        type=float,
        default=None,
        help="Override scripts/verify full warm sleep duration in seconds",
    )
    parser.add_argument(
        "--cold-penalty-secs",
        type=float,
        default=None,
        help="Override extra cold-build penalty when SWARM_DERIVED_DATA is cold/absent",
    )
    parser.add_argument(
        "--worker-stagger-secs",
        type=float,
        default=None,
        help="Override stagger unit between mock workers (seconds)",
    )
    parser.add_argument(
        "--disk-floor-gb",
        type=float,
        default=0.5,
        help="Disk floor passed to Arm B swarm run (GiB, default: 0.5)",
    )
    parser.add_argument(
        "--skip-calibrate-concurrency",
        action="store_true",
        help="Pass --skip-concurrency to swarm calibrate (auto-enabled in --quick if needed)",
    )
    parser.add_argument(
        "--run-timeout",
        type=int,
        default=1800,
        help="Timeout in seconds for a single swarm invocation (default: 1800)",
    )
    parser.add_argument(
        "--keep-work",
        action="store_true",
        help="Keep auto-created temporary scratch directory after completion",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print structured JSON summary to stdout instead of Markdown",
    )
    return parser


def main() -> int:
    parser = build_parser()
    args = parser.parse_args()

    arms = [a for group in args.arms for a in group.split(",") if a]
    unknown = [a for a in arms if a not in ALL_ARMS]
    if unknown or not arms:
        parser.error(f"unknown arms: {', '.join(unknown) or '(none given)'}")
    if args.reps < 1:
        parser.error("--reps must be positive")

    preset_name = "quick" if args.quick else ("realistic" if args.realistic else "default")
    preset = PRESETS[preset_name]
    args.fast_secs = preset["fast_secs"] if args.fast_secs is None else args.fast_secs
    args.full_secs = preset["full_secs"] if args.full_secs is None else args.full_secs
    args.cold_penalty_secs = (
        preset["cold_penalty_secs"] if args.cold_penalty_secs is None else args.cold_penalty_secs
    )
    args.worker_stagger_secs = (
        preset["worker_stagger_secs"]
        if args.worker_stagger_secs is None
        else args.worker_stagger_secs
    )
    if args.fast_secs < 0 or args.full_secs < 0 or args.cold_penalty_secs < 0:
        parser.error("timing parameters must be non-negative")

    args.swarm_bin = resolve_swarm_bin(args.swarm_bin)

    auto_work = args.work is None
    if auto_work:
        work = pathlib.Path(tempfile.mkdtemp(prefix="swarm-exclusive-train-")).resolve()
    else:
        work = args.work.resolve()
        work.mkdir(parents=True, exist_ok=True)

    explicit_out = args.out is not None
    args.out = (args.out.resolve() if explicit_out else (work / "results"))
    args.out.mkdir(parents=True, exist_ok=True)

    session = work / f"session-{time.time_ns()}"
    session.mkdir(parents=True, exist_ok=True)

    probe_env = clean_env(session / "probe-home")
    caps = probe_capabilities(args.swarm_bin, probe_env)
    required = ("calibrate", "train", "fast_test", "publish_policy", "identity_protect")
    missing = [key for key in required if not caps[key]]

    specs = task_specs(args.worker_stagger_secs)
    tasks, runner = generate_tasks(session, specs)

    rows = {arm: [] for arm in arms}
    skipped = {}
    if ARM_V02 in arms and missing:
        skipped[ARM_V02] = (
            f"skipped: swarm binary lacks v0.2 flags ({', '.join(missing)}); "
            "build a swarm binary with these capabilities"
        )

    bench_started = time.monotonic()
    for rep in range(1, args.reps + 1):
        for arm in arms:
            if arm in skipped:
                continue
            print(f"== {arm} rep {rep} ({preset_name})", flush=True)
            row = run_arm(args, caps, arm, rep, session, specs, tasks, runner)
            rows[arm].append(row)
            print(
                f"   status={row['status']} wall={row.get('wall_s')}s "
                f"gates={row.get('gate_runs')} (fast={row.get('fast_gates')}, full={row.get('full_gates')}) "
                f"warm_hits={row.get('warm_hits')} lock_contended={row.get('lock_contended')} "
                f"full_suite={row.get('full_suite')}",
                flush=True,
            )
            write_tsv(args.out / arm / "results.tsv", rows[arm])

    summaries = []
    for arm in arms:
        if arm in skipped:
            write_tsv(args.out / arm / "results.tsv", [])
            summaries.append(
                {"arm": arm, "status": "skipped", "runs": 0, "reason": skipped[arm]}
            )
        else:
            summaries.append(summarize_arm(arm, rows[arm]))

    config = {
        "preset": preset_name,
        "reps": args.reps,
        "fast_secs": args.fast_secs,
        "full_secs": args.full_secs,
        "cold_penalty_secs": args.cold_penalty_secs,
        "worker_stagger_secs": args.worker_stagger_secs,
        "tasks": len(specs),
        "clean_tasks": sum(1 for s in specs if not s["broken"]),
        "broken_tasks": sum(1 for s in specs if s["broken"]),
        "swarm_bin": args.swarm_bin,
        "capabilities": caps,
        "total_bench_s": round(time.monotonic() - bench_started, 3),
        "out_dir": str(args.out),
    }

    write_summary(args.out, config, summaries, rows, args.json)
    if not args.json:
        print(f"Artifacts written to {args.out}")

    if auto_work and explicit_out and not args.keep_work:
        shutil.rmtree(work, ignore_errors=True)

    return 1 if any(s["status"] == "failed" for s in summaries) else 0


if __name__ == "__main__":
    sys.exit(main())
