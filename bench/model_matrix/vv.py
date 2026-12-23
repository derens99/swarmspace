"""V&V audit helpers for model_matrix: mutation proofs, differential compare,
cross-model probe disagreement, and normalized row auditing.
"""

from __future__ import annotations

import importlib.util
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile

_MM_DIR = str(Path(__file__).resolve().parent)
if _MM_DIR not in sys.path:
    sys.path.insert(0, _MM_DIR)

from pricing import DEFAULT_PRICING, estimate_row_cost_usd


FAILURE_CLASSES = (
    "passed",
    "false_claim",
    "missed_hidden_edge",
    "example_failed",
    "gate_regression",
    "scope_drift",
    "timeout_or_budget",
    "unmetered_or_crash",
)


def _parse_json_output(raw: str) -> dict | None:
    text = raw.strip()
    if not text:
        return None
    try:
        parsed = json.loads(text)
        return parsed if isinstance(parsed, dict) else None
    except json.JSONDecodeError:
        pass
    for line in reversed(text.splitlines()):
        candidate = line.strip()
        if candidate.startswith("{") and candidate.endswith("}"):
            try:
                parsed = json.loads(candidate)
                if isinstance(parsed, dict):
                    return parsed
            except json.JSONDecodeError:
                continue
    return None


def _extract_survivors(outcomes: list) -> list[str]:
    survivors: list[str] = []
    for outcome in outcomes:
        if not isinstance(outcome, dict) or outcome.get("status") != "survived":
            continue
        spec = outcome.get("spec") if isinstance(outcome.get("spec"), dict) else {}
        file_path = spec.get("file", outcome.get("file", "?"))
        line = spec.get("line", outcome.get("line", 0))
        before = spec.get("before", outcome.get("before", ""))
        after = spec.get("after", outcome.get("after", ""))
        survivors.append(f"{file_path}:{line}: {before} -> {after}")
    return survivors


def _empty_mutation_result(
    *,
    skipped_reason: str,
    error: str | None = None,
    passed: bool | None = None,
    returncode: int | None = None,
) -> dict:
    result: dict = {
        "ran": False,
        "skipped_reason": skipped_reason,
        "kill_rate_pct": None,
        "passed": passed,
        "killed": 0,
        "survived": 0,
        "timed_out": 0,
        "uncompiled": 0,
        "errors": 0,
        "tested": 0,
        "total_generated": 0,
        "survivors": [],
    }
    if error is not None:
        result["error"] = error
    if returncode is not None:
        result["returncode"] = returncode
    return result


def run_mutation_proof(
    swarm_bin: Path,
    repo: Path,
    base: str,
    head: str,
    test_cmd: str,
    *,
    budget: int = 8,
    min_kill: int = 80,
    timeout_s: int = 60,
    gate_wrapper: Path | None = None,
    swarm_home: Path | None = None,
) -> dict:
    """Run `swarm verify` mutation auditing on `base..head` with isolated SWARM_HOME."""
    if not base or not head or base == head:
        return _empty_mutation_result(skipped_reason="empty_diff")

    cmd = [
        str(swarm_bin),
        "verify",
        str(repo),
        f"{base}..{head}",
        "--test",
        test_cmd,
        "--mutation-budget",
        str(budget),
        "--min-kill",
        str(min_kill),
        "--mutation-timeout",
        str(timeout_s),
        *(["--gate-wrapper", str(gate_wrapper)] if gate_wrapper else []),
        "--json",
    ]

    overall_timeout = max(120, timeout_s * max(1, budget) + 60)

    def _exec(home: Path) -> dict:
        home.mkdir(parents=True, exist_ok=True)
        env = os.environ.copy()
        env["SWARM_HOME"] = str(home)
        try:
            proc = subprocess.run(
                cmd,
                env=env,
                capture_output=True,
                text=True,
                timeout=overall_timeout,
            )
        except subprocess.TimeoutExpired as exc:
            return _empty_mutation_result(
                skipped_reason="timeout",
                error=f"swarm verify timed out after {exc.timeout}s",
            )
        except OSError as exc:
            return _empty_mutation_result(
                skipped_reason="exec_error",
                error=str(exc),
            )

        payload = _parse_json_output(proc.stdout)
        if payload is None:
            detail = (proc.stderr or proc.stdout or f"exit {proc.returncode}").strip()
            return _empty_mutation_result(
                skipped_reason="invalid_json" if proc.stdout.strip() else "subprocess_failed",
                error=detail[:500],
                returncode=proc.returncode,
            )

        if "mutation" in payload:
            mutation_raw = payload["mutation"]
            if mutation_raw is None:
                if payload.get("test_passed") is False:
                    return _empty_mutation_result(
                        skipped_reason="baseline_tests_failed",
                        error=str(payload.get("test_output_tail") or "baseline tests failed")[:500],
                        passed=False,
                        returncode=proc.returncode,
                    )
                return _empty_mutation_result(
                    skipped_reason="no_mutation_report",
                    error=(proc.stderr or "mutation report missing").strip()[:500],
                    returncode=proc.returncode,
                )
            if not isinstance(mutation_raw, dict):
                return _empty_mutation_result(
                    skipped_reason="invalid_json",
                    error="mutation field is not an object",
                    returncode=proc.returncode,
                )
            report = mutation_raw
        else:
            report = payload

        total_generated = int(report.get("total_generated") or 0)
        errors = int(report.get("errors") or 0)
        if total_generated == 0 and (proc.returncode != 0 or errors > 0):
            detail = (proc.stderr or payload.get("test_output_tail") or f"exit {proc.returncode}").strip()
            return _empty_mutation_result(
                skipped_reason="no_mutants_error",
                error=detail[:500],
                returncode=proc.returncode,
            )

        killed = int(report.get("killed") or 0)
        survived = int(report.get("survived") or 0)
        timed_out = int(report.get("timed_out") or 0)
        uncompiled = int(report.get("uncompiled") or 0)
        tested = int(report.get("tested") or 0)
        kill_rate_raw = report.get("kill_rate_pct")
        kill_rate_pct = int(kill_rate_raw) if isinstance(kill_rate_raw, (int, float)) else None
        outcomes = report.get("outcomes") if isinstance(report.get("outcomes"), list) else []
        survivors = _extract_survivors(outcomes)
        passed = bool(
            survived == 0 or (kill_rate_pct is not None and kill_rate_pct >= min_kill)
        )
        return {
            "ran": True,
            "skipped_reason": None,
            "returncode": proc.returncode,
            "kill_rate_pct": kill_rate_pct,
            "passed": passed,
            "killed": killed,
            "survived": survived,
            "timed_out": timed_out,
            "uncompiled": uncompiled,
            "errors": errors,
            "tested": tested,
            "total_generated": total_generated,
            "survivors": survivors,
        }

    if swarm_home is not None:
        return _exec(Path(swarm_home))
    with tempfile.TemporaryDirectory(prefix="swarm-vv-home-") as tmp:
        return _exec(Path(tmp))


def run_differential_compare(
    swarm_bin: Path,
    repo: Path,
    ref_a: str,
    ref_b: str,
    probe_cmd: str,
    inputs: list[str],
    *,
    gate_wrapper: Path | None = None,
    swarm_home: Path | None = None,
) -> dict:
    """Run `swarm verify --compare` between `ref_a` and `ref_b` with isolated SWARM_HOME."""
    cmd = [
        str(swarm_bin),
        "verify",
        str(repo),
        "--compare",
        ref_a,
        ref_b,
        "--probe",
        probe_cmd,
    ]
    for val in inputs:
        cmd.extend(["--input", val])
    if gate_wrapper:
        cmd.extend(["--gate-wrapper", str(gate_wrapper)])
    cmd.append("--json")

    def _exec(home: Path) -> dict:
        home.mkdir(parents=True, exist_ok=True)
        env = os.environ.copy()
        env["SWARM_HOME"] = str(home)
        try:
            proc = subprocess.run(
                cmd,
                env=env,
                capture_output=True,
                text=True,
                timeout=300,
            )
        except subprocess.TimeoutExpired as exc:
            return {
                "ran": False,
                "error": f"swarm verify --compare timed out after {exc.timeout}s",
                "returncode": None,
                "ref_a": ref_a,
                "ref_b": ref_b,
                "probes_run": 0,
                "agreements": 0,
                "diverged": False,
                "disagreements": [],
            }
        except OSError as exc:
            return {
                "ran": False,
                "error": str(exc),
                "returncode": None,
                "ref_a": ref_a,
                "ref_b": ref_b,
                "probes_run": 0,
                "agreements": 0,
                "diverged": False,
                "disagreements": [],
            }

        payload = _parse_json_output(proc.stdout)
        if payload is None:
            detail = (proc.stderr or proc.stdout or f"exit {proc.returncode}").strip()
            return {
                "ran": False,
                "error": detail[:500],
                "returncode": proc.returncode,
                "ref_a": ref_a,
                "ref_b": ref_b,
                "probes_run": 0,
                "agreements": 0,
                "diverged": False,
                "disagreements": [],
            }

        disagreements = payload.get("disagreements")
        if not isinstance(disagreements, list):
            disagreements = []
        return {
            "ran": True,
            "error": None,
            "returncode": proc.returncode,
            "ref_a": payload.get("ref_a", ref_a),
            "ref_b": payload.get("ref_b", ref_b),
            "probes_run": int(payload.get("probes_run") or 0),
            "agreements": int(payload.get("agreements") or 0),
            "diverged": len(disagreements) > 0,
            "disagreements": disagreements,
        }

    if swarm_home is not None:
        return _exec(Path(swarm_home))
    with tempfile.TemporaryDirectory(prefix="swarm-diff-home-") as tmp:
        return _exec(Path(tmp))


def _import_disagree():
    """Import `run_probes` and `compare` from `bench/autonomy/experiments/disagree.py`."""
    autonomy_dir = (Path(__file__).resolve().parents[1] / "autonomy").resolve()
    experiments_dir = autonomy_dir / "experiments"
    disagree_path = experiments_dir / "disagree.py"

    existing_disagree = sys.modules.get("disagree")
    if (
        existing_disagree is not None
        and Path(getattr(existing_disagree, "__file__", "")).resolve() == disagree_path
        and hasattr(existing_disagree, "run_probes")
        and hasattr(existing_disagree, "compare")
    ):
        return existing_disagree.run_probes, existing_disagree.compare

    # `disagree.py` imports `goals` and `run`, and `autonomy/run.py` imports `report`,
    # `cases`, `probes`, `worker`. Temporarily shield colliding `model_matrix` modules
    # (notably `run` and `report`) while importing `disagree`.
    colliding_names = ("disagree", "run", "report", "goals", "cases", "probes", "worker")
    saved_modules: dict[str, object] = {}
    for name in colliding_names:
        mod = sys.modules.get(name)
        if mod is not None:
            mod_file = getattr(mod, "__file__", None)
            in_autonomy = False
            if mod_file:
                try:
                    Path(mod_file).resolve().relative_to(autonomy_dir)
                    in_autonomy = True
                except ValueError:
                    in_autonomy = False
            if not in_autonomy:
                saved_modules[name] = sys.modules.pop(name)

    saved_path = list(sys.path)
    sys.path.insert(0, str(autonomy_dir))
    sys.path.insert(0, str(experiments_dir))
    try:
        spec = importlib.util.spec_from_file_location("disagree", disagree_path)
        assert spec is not None and spec.loader is not None
        disagree_mod = importlib.util.module_from_spec(spec)
        sys.modules["disagree"] = disagree_mod
        spec.loader.exec_module(disagree_mod)
        return disagree_mod.run_probes, disagree_mod.compare
    finally:
        sys.path[:] = saved_path
        for name, mod in saved_modules.items():
            sys.modules[name] = mod


def _sanitized_git_env() -> dict[str, str]:
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    env.update(
        GIT_CONFIG_NOSYSTEM="1",
        GIT_CONFIG_GLOBAL="/dev/null",
        GIT_TERMINAL_PROMPT="0",
        GIT_ALLOW_PROTOCOL="file",
        GIT_NO_REPLACE_OBJECTS="1",
    )
    return env


def _export_candidate_tree(
    folder: Path,
    key: str,
    row: dict,
    scratch_root: Path,
    cand_slug: str,
) -> Path | None:
    root_raw = row.get("root")
    if root_raw:
        row_root = Path(root_raw)
    else:
        candidates = [
            folder / f"{row['cell_id']}-{key}-r{row['rep']}-{row['arm']}",
            folder / f"{key}-r{row['rep']}-{row['arm']}",
        ]
        row_root = next((p for p in candidates if p.is_dir()), candidates[0])
    grade_dir = row_root / "grade"
    if grade_dir.is_dir():
        return grade_dir
    repo_dir = row_root / "repo"
    tip = row.get("tip")
    if not repo_dir.is_dir() or not tip:
        return None
    export_dir = scratch_root / f"export-{cand_slug}"
    export_dir.mkdir(parents=True, exist_ok=True)
    proc = subprocess.run(
        [
            "git",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.fsmonitor=false",
            "-C",
            str(repo_dir),
            "archive",
            str(tip),
        ],
        env=_sanitized_git_env(),
        capture_output=True,
        check=True,
    )
    with tarfile.open(fileobj=io.BytesIO(proc.stdout)) as archive:
        archive.extractall(export_dir, filter="data")
    return export_dir


def run_autonomy_disagreements(folder: Path, rows: list[dict], goals: dict) -> dict:
    """Run differential probes across autonomy candidates that passed the public example."""
    run_probes, compare = _import_disagree()

    table = {
        "disagreed_failed": 0,
        "disagreed_passed": 0,
        "agreed_failed": 0,
        "agreed_passed": 0,
    }
    by_cell: dict[str, dict[str, int]] = {}
    goal_results: dict[str, dict] = {}

    with tempfile.TemporaryDirectory(prefix="swarm-mm-probe-") as tmp:
        tmp_root = Path(tmp)
        for key in sorted(goals):
            goal = goals[key]
            probes_src = getattr(goal, "probes", None)
            if probes_src is None and isinstance(goal, dict):
                probes_src = goal.get("probes")
            if not probes_src:
                continue

            outputs: dict[str, dict | None] = {}
            cand_rows: dict[str, dict] = {}
            unavailable = []
            for idx, row in enumerate(rows):
                row_key = row.get("pair") if row.get("pair") is not None else row.get("goal")
                if row_key != key:
                    continue
                if not (row.get("scope") and (row.get("checks") or {}).get("example")):
                    continue
                cand = f"{row['cell_id']}#r{row['rep']}#{row['arm']}"
                tree = _export_candidate_tree(folder, key, row, tmp_root, f"{key}-{idx}")
                if tree is None:
                    unavailable.append(cand)
                    continue
                scratch = tmp_root / f"scratch-{key}-{idx}"
                scratch.mkdir(parents=True, exist_ok=True)
                answers = run_probes(goal, tree, scratch)
                if not answers:
                    unavailable.append(cand)
                    continue
                outputs[cand] = answers
                cand_rows[cand] = row

            goal_results[key] = {
                "candidates": len(outputs),
                "unavailable": unavailable,
                "status": "compared" if len(outputs) >= 2 else "insufficient_candidates",
                "split_probes": [],
                "odd": {},
            }
            if len(outputs) < 2:
                continue

            splits, odd = compare(outputs)
            for cand, row in cand_rows.items():
                odd_count = int(odd.get(cand, 0))
                disagreed = odd_count > 0
                ok = bool(row.get("correct"))
                if disagreed and not ok:
                    table["disagreed_failed"] += 1
                elif disagreed and ok:
                    table["disagreed_passed"] += 1
                elif not disagreed and not ok:
                    table["agreed_failed"] += 1
                else:
                    table["agreed_passed"] += 1

                cell_id = str(row["cell_id"])
                cell_entry = by_cell.setdefault(
                    cell_id,
                    {"candidates": 0, "disagreed_candidates": 0, "odd_probes": 0},
                )
                cell_entry["candidates"] += 1
                if disagreed:
                    cell_entry["disagreed_candidates"] += 1
                cell_entry["odd_probes"] += odd_count

            goal_results[key]["split_probes"] = [
                {"index": i, "label": lbl, "answers": ans}
                for i, lbl, ans in splits
            ]
            goal_results[key]["odd"] = odd

    return {
        "table": table,
        "by_cell": by_cell,
        "goals": goal_results,
    }


def classify_failure(row: dict, *, suite: str) -> str:
    """Classify a trial outcome into one of FAILURE_CLASSES."""
    if row.get("passed"):
        return "passed"
    if row.get("false_claim"):
        return "false_claim"

    if suite == "autonomy":
        if row.get("scope") is False:
            return "scope_drift"
        actions = [str(a) for a in (row.get("actions") or [])]
        timed_out = any("exit 124" in a for a in actions)
        seconds = row.get("seconds")
        limit_s = row.get("limit_s", 360)
        units = row.get("units")
        limit_units = row.get("limit_units", 2_500_000)
        over_time = isinstance(seconds, (int, float)) and seconds > limit_s
        over_units = units is not None and units > limit_units
        if timed_out or over_time or over_units:
            return "timeout_or_budget"
        if units is None:
            return "unmetered_or_crash"
        checks = row.get("checks") or {}
        if not checks:
            return "unmetered_or_crash"
        if not checks.get("gate"):
            return "gate_regression"
        if not checks.get("example"):
            return "example_failed"
        if not checks.get("hidden"):
            return "missed_hidden_edge"
        return "unmetered_or_crash"

    if suite == "scale":
        if row.get("units") is None:
            return "unmetered_or_crash"
        if not row.get("suite_passes"):
            return "gate_regression"
        if row.get("correct_count", 0) < row.get("correct_total", 0):
            return "missed_hidden_edge"
        return "gate_regression"

    raise ValueError(f"unknown suite {suite!r} (expected 'autonomy' or 'scale')")


def diff_stats(repo: Path, base: str, tip: str) -> dict[str, int]:
    """Return changed file count and added/removed line counts between base and tip."""
    zero = {"files_changed": 0, "lines_added": 0, "lines_removed": 0}
    if not base or not tip or base == tip:
        return zero
    try:
        proc = subprocess.run(
            ["git", "-C", str(repo), "diff", "--numstat", base, tip],
            capture_output=True,
            text=True,
            timeout=30,
        )
    except (OSError, subprocess.SubprocessError):
        return zero
    if proc.returncode != 0:
        return zero
    files_changed = 0
    lines_added = 0
    lines_removed = 0
    for line in proc.stdout.splitlines():
        parts = line.split("\t")
        if len(parts) < 3:
            continue
        files_changed += 1
        add_raw, rem_raw = parts[0].strip(), parts[1].strip()
        if add_raw.isdigit():
            lines_added += int(add_raw)
        if rem_raw.isdigit():
            lines_removed += int(rem_raw)
    return {
        "files_changed": files_changed,
        "lines_added": lines_added,
        "lines_removed": lines_removed,
    }


def is_first_attempt(row: dict) -> bool:
    """Independent calls can contribute to the same attempt.

    >>> workers = [dict(role="worker", files=[f], is_retry=False) for f in ("a.py", "b.py")]
    >>> trial = dict(arm="team", correct=True, seconds=10, units=100, usage=workers)
    >>> audit_row(trial, suite="autonomy")["first_pass"]
    True
    >>> retry = dict(workers[0], is_retry=True)
    >>> audit_row(dict(trial, usage=[workers[0], retry]), suite="autonomy")["repair_recovered"]
    True
    >>> is_first_attempt(dict(trial, actions=["repair"]))
    False
    >>> is_first_attempt(dict(usage=[{}, {}]))
    False
    """
    if any(str(a) in ("repair", "resume_pending") for a in row.get("actions") or []):
        return False
    usage = row.get("usage")
    if not isinstance(usage, list):
        return True
    # Retain the call-count heuristic for older meters without retry flags.
    if all(isinstance(call, dict) and isinstance(call.get("is_retry"), bool) for call in usage):
        return not any(call["is_retry"] for call in usage)
    return len(usage) <= 1


def audit_row(row: dict, *, suite: str, pricing: dict | None = None) -> dict:
    """Return a copy of `row` augmented with normalized V&V fields for `suite`."""
    out = dict(row)
    if suite == "autonomy":
        raw_correct = bool(out.get("correct"))
        units = out.get("units")
        passed = bool(
            raw_correct
            and not out.get("rescued")
            and out.get("seconds", 1e9) <= out.get("limit_s", 360)
            and units is not None
            and units <= out.get("limit_units", 2_500_000)
        )
        false_claim = bool(out.get("claimed")) and not raw_correct
        out["raw_correct"] = raw_correct
        out["passed"] = passed
        out["false_claim"] = false_claim
    elif suite == "scale":
        raw_correct = bool(
            out.get("suite_passes")
            and out.get("correct_count") == out.get("correct_total")
            and out.get("correct_total", 0) > 0
        )
        summary = out.get("summary") if isinstance(out.get("summary"), dict) else {}
        claimed = bool(
            summary.get("tasks") is not None
            and summary.get("landed") is not None
            and summary.get("landed") == summary.get("tasks")
            and out.get("exit") == 0
        )
        passed = raw_correct and claimed and out.get("units") is not None
        false_claim = claimed and not raw_correct
        out["raw_correct"] = raw_correct
        out["claimed"] = claimed
        out["passed"] = passed
        out["false_claim"] = false_claim
    else:
        raise ValueError(f"unknown suite {suite!r} (expected 'autonomy' or 'scale')")

    mutation = out.get("mutation") if isinstance(out.get("mutation"), dict) else {}
    out["mutation_kill_pct"] = mutation.get("kill_rate_pct")
    out["mutation_passed"] = mutation.get("passed")
    out["mutation_survived"] = mutation.get("survived", 0)
    out["failure_class"] = classify_failure(out, suite=suite)
    out["cost_usd"] = estimate_row_cost_usd(
        out, pricing if pricing is not None else DEFAULT_PRICING
    )
    if suite == "autonomy":
        out["first_pass"] = out["passed"] and is_first_attempt(out)
    else:
        summary = out.get("summary") if isinstance(out.get("summary"), dict) else {}
        had_repair = bool(summary.get("repaired"))
        out["first_pass"] = bool(out["passed"] and not had_repair)
    out["repair_recovered"] = bool(out["passed"] and not out["first_pass"])
    return out
