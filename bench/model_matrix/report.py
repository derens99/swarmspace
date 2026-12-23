"""Scorecard, Pareto frontier, statistical comparisons, and Markdown/JSON
reporting for model_matrix V&V runs.
"""

from __future__ import annotations

from collections import Counter
import math
from statistics import median

SPEND_FRACTIONS = (0.1, 0.25, 0.5, 1.0)
_EFFORTS = ("low", "medium", "high", "xhigh", "max")
_LADDER_TRANSITIONS = (
    ("low", "medium"),
    ("low", "high"),
    ("low", "xhigh"),
    ("medium", "high"),
    ("high", "xhigh"),
    ("medium", "xhigh"),
    ("high", "max"),
    ("xhigh", "max"),
)
_DEFAULT_LIMIT_UNITS = 2_500_000


def sign_test(wins: int, losses: int) -> float:
    """One-sided exact binomial test: P(Binomial(wins + losses, 0.5) >= wins)."""
    n = wins + losses
    if n <= 0:
        return 1.0
    return sum(math.comb(n, k) for k in range(wins, n + 1)) / (2**n)


def wilson_ci(successes: int, total: int, z: float = 1.959964) -> tuple[float, float]:
    """Return 95% Wilson score confidence interval `(low, high)` in `[0.0, 1.0]`."""
    if total <= 0:
        return (0.0, 0.0)
    p = successes / total
    z2 = z * z
    denom = 1.0 + z2 / total
    center = (p + z2 / (2.0 * total)) / denom
    half = (z * math.sqrt((p * (1.0 - p) + z2 / (4.0 * total)) / total)) / denom
    return (round(max(0.0, center - half), 4), round(min(1.0, center + half), 4))


def percentile(values: list[float], p: float) -> float | None:
    """Linear-interpolated percentile for `p` in `[0.0, 1.0]`."""
    if not values:
        return None
    ordered = sorted(float(v) for v in values)
    if len(ordered) == 1:
        return ordered[0]
    pos = max(0.0, min(1.0, p)) * (len(ordered) - 1)
    lo = int(math.floor(pos))
    hi = int(math.ceil(pos))
    if lo == hi:
        return ordered[lo]
    frac = pos - lo
    return ordered[lo] * (1.0 - frac) + ordered[hi] * frac


def _cost_or_units_key(cell_stats: list[dict]) -> str:
    """Use `median_cost_usd` for Pareto when every metered cell has cost data."""
    metered = [s for s in cell_stats if s.get("median_units") is not None]
    if metered and all(s.get("median_cost_usd") is not None for s in metered):
        return "median_cost_usd"
    return "median_units"


def _dominates(a: dict, b: dict, *, cost_key: str = "median_units") -> bool:
    a_cost = a.get(cost_key)
    b_cost = b.get(cost_key)
    if (
        a.get("solve_rate") is None
        or a_cost is None
        or a.get("median_seconds") is None
    ):
        return False
    if (
        b.get("solve_rate") is None
        or b_cost is None
        or b.get("median_seconds") is None
    ):
        return False
    if not (
        a["solve_rate"] >= b["solve_rate"]
        and a_cost <= b_cost
        and a["median_seconds"] <= b["median_seconds"]
    ):
        return False
    return (
        a["solve_rate"] > b["solve_rate"]
        or a_cost < b_cost
        or a["median_seconds"] < b["median_seconds"]
    )


def pareto_frontier(cell_stats: list[dict]) -> set[str]:
    """Return cell_ids not strictly dominated on (solve_rate↑, cost↓, median_seconds↓).

    Prefers `median_cost_usd` when all metered cells report USD cost, else falls
    back to `median_units`. Cells missing cost/units cannot dominate others.
    """
    cost_key = _cost_or_units_key(cell_stats)
    frontier: set[str] = set()
    for candidate in cell_stats:
        cid = candidate["cell_id"]
        dominated = any(
            other["cell_id"] != cid and _dominates(other, candidate, cost_key=cost_key)
            for other in cell_stats
        )
        if not dominated:
            frontier.add(cid)
    return frontier


def _infer_cell_meta(cell_id: str, cell_rows: list[dict]) -> tuple[str, str, str, bool]:
    for row in cell_rows:
        family = row.get("family")
        effort = row.get("effort")
        provider = row.get("provider", "")
        if family and effort:
            is_auto = bool(row.get("is_auto")) or family == "auto" or provider == "auto"
            return str(provider), str(family), str(effort), is_auto

    if cell_id == "auto" or cell_id.startswith("auto-") or cell_id.startswith("auto:"):
        return "auto", "auto", "auto", True

    provider = ""
    rest = cell_id
    for p in ("codex-", "claude-"):
        if rest.startswith(p):
            provider = p[:-1]
            rest = rest[len(p) :]
            break

    effort = "-"
    for eff in _EFFORTS:
        suffix = f"-{eff}"
        if rest.endswith(suffix) and len(rest) > len(suffix):
            effort = eff
            rest = rest[: -len(suffix)]
            break

    family = rest or cell_id
    return provider, family, effort, False


def _row_passed(row: dict) -> bool:
    if "passed" in row:
        return bool(row["passed"])
    return bool(row.get("correct")) and not bool(row.get("rescued"))


def _row_raw_correct(row: dict) -> bool:
    if "raw_correct" in row:
        return bool(row["raw_correct"])
    if row.get("suite") == "scale":
        return bool(
            row.get("suite_passes")
            and row.get("correct_count") == row.get("correct_total")
            and row.get("correct_total", 0) > 0
        )
    return bool(row.get("correct"))


def _row_false_claim(row: dict) -> bool:
    if "false_claim" in row:
        return bool(row["false_claim"])
    return bool(row.get("claimed")) and not _row_raw_correct(row)


def _row_kill_pct(row: dict) -> float | None:
    if "mutation_kill_pct" in row:
        return row["mutation_kill_pct"]
    mut = row.get("mutation")
    if isinstance(mut, dict):
        return mut.get("kill_rate_pct")
    return None


def summarize_cells(
    rows: list[dict],
    cells: list[str],
    *,
    disagreement: dict | None = None,
    pricing: dict[str, dict[str, float]] | None = None,
) -> list[dict]:
    """Compute per-cell scorecard metrics including CI, p90, cost, taxonomy, and Pareto.

    >>> calls = [dict(role="worker", is_retry=False) for _ in range(2)]
    >>> row = dict(cell_id="team", passed=True, usage=calls)
    >>> summary, = summarize_cells([row], ["team"])
    >>> summary["first_pass_count"], summary["repair_recovered_count"]
    (1, 0)
    """
    from pricing import estimate_row_cost_usd
    from vv import classify_failure, is_first_attempt

    dis_by_cell = (disagreement or {}).get("by_cell") or {}
    summaries: list[dict] = []

    for cid in cells:
        cell_rows = [r for r in rows if r.get("cell_id") == cid]
        n = len(cell_rows)
        provider, family, effort, is_auto = _infer_cell_meta(cid, cell_rows)
        solved = sum(1 for r in cell_rows if _row_passed(r))
        raw_correct = sum(1 for r in cell_rows if _row_raw_correct(r))
        false_claims = sum(1 for r in cell_rows if _row_false_claim(r))
        solve_rate = (solved / n) if n else 0.0
        ci_low, ci_high = wilson_ci(solved, n)

        secs = [float(r["seconds"]) for r in cell_rows if r.get("seconds") is not None]
        median_seconds = round(float(median(secs)), 2) if secs else None
        p90_raw = percentile(secs, 0.90)
        p90_seconds = round(p90_raw, 2) if p90_raw is not None else None

        units_known = [r["units"] for r in cell_rows if r.get("units") is not None]
        complete_units = n > 0 and len(units_known) == n
        median_units = round(median(units_known)) if complete_units else None
        total_units = sum(units_known) if complete_units else None

        costs: list[float] = []
        for r in cell_rows:
            c = r.get("cost_usd")
            if c is None:
                c = estimate_row_cost_usd(r, pricing)
            if isinstance(c, (int, float)) and not isinstance(c, bool):
                costs.append(float(c))
        complete_costs = n > 0 and len(costs) == n
        median_cost_usd = round(float(median(costs)), 5) if complete_costs else None
        total_cost_usd = round(sum(costs), 5) if complete_costs else None
        p90_cost_raw = percentile(costs, 0.90) if complete_costs else None
        p90_cost_usd = round(p90_cost_raw, 5) if p90_cost_raw is not None else None

        calls = sum(int(r.get("calls") or 0) for r in cell_rows)

        kills = [k for k in (_row_kill_pct(r) for r in cell_rows) if k is not None]
        median_kill_pct = round(float(median(kills)), 1) if kills else None

        cell_dis = dis_by_cell.get(cid) or {}
        odd_probes = int(cell_dis.get("odd_probes") or 0)
        disagreed_candidates = int(cell_dis.get("disagreed_candidates") or 0)

        first_pass_count = 0
        repair_recovered_count = 0
        failure_counts: Counter[str] = Counter()
        line_totals: list[int] = []
        for r in cell_rows:
            fc = r.get("failure_class")
            if not fc:
                row_suite = str(r.get("suite") or ("scale" if r.get("correct_total") is not None else "autonomy"))
                fc = classify_failure(r, suite=row_suite)
            failure_counts[str(fc)] += 1
            if _row_passed(r):
                first_pass = r["first_pass"] if "first_pass" in r else is_first_attempt(r)
                if first_pass:
                    first_pass_count += 1
                else:
                    repair_recovered_count += 1
            ds = r.get("diff_stats")
            if isinstance(ds, dict):
                line_totals.append(int(ds.get("lines_added") or 0) + int(ds.get("lines_removed") or 0))
        median_lines_changed = round(float(median(line_totals)), 1) if line_totals else None

        summaries.append(
            {
                "cell_id": cid,
                "provider": provider,
                "family": family,
                "effort": effort,
                "is_auto": is_auto,
                "trials": n,
                "solved": solved,
                "raw_correct": raw_correct,
                "false_claims": false_claims,
                "solve_rate": solve_rate,
                "ci_low": ci_low,
                "ci_high": ci_high,
                "median_mutation_kill_pct": median_kill_pct,
                "probe_disagreements": odd_probes,
                "disagreed_candidates": disagreed_candidates,
                "median_seconds": median_seconds,
                "p90_seconds": p90_seconds,
                "median_units": median_units,
                "total_units": total_units,
                "median_cost_usd": median_cost_usd,
                "total_cost_usd": total_cost_usd,
                "p90_cost_usd": p90_cost_usd,
                "known_units_trials": len(units_known),
                "calls": calls,
                "first_pass_count": first_pass_count,
                "repair_recovered_count": repair_recovered_count,
                "median_lines_changed": median_lines_changed,
                "failure_counts": dict(sorted(failure_counts.items())),
                "pareto": False,
            }
        )

    populated = [s for s in summaries if s["trials"] > 0]
    frontier = pareto_frontier(populated)
    for s in summaries:
        s["pareto"] = s["cell_id"] in frontier and s["trials"] > 0
    return summaries


def pairwise_comparisons(
    rows: list[dict],
    pairs: list[tuple[str, str]],
) -> list[dict]:
    """Compare ordered cell pairs `(a, b)` matched on `(suite, pair, rep, arm)`."""
    blocks: dict[tuple, dict[str, dict]] = {}
    for row in rows:
        bk = (row.get("suite"), row.get("pair"), row.get("rep"), row.get("arm"))
        cid = row.get("cell_id")
        if cid is not None:
            blocks.setdefault(bk, {})[str(cid)] = row

    results: list[dict] = []
    for a_id, b_id in pairs:
        matched = [
            (blk[a_id], blk[b_id])
            for blk in blocks.values()
            if a_id in blk and b_id in blk
        ]
        a_only = 0
        b_only = 0
        ties = 0
        both_passed = 0
        both_pairs: list[tuple[dict, dict]] = []
        for ra, rb in matched:
            pa = _row_passed(ra)
            pb = _row_passed(rb)
            if pa and not pb:
                a_only += 1
            elif pb and not pa:
                b_only += 1
            else:
                ties += 1
            if pa and pb:
                both_passed += 1
                both_pairs.append((ra, rb))

        sec_pairs = [
            (ra["seconds"], rb["seconds"])
            for ra, rb in both_pairs
            if ra.get("seconds") is not None and rb.get("seconds") is not None
        ]
        base_sec = sum(sb for _, sb in sec_pairs)
        time_ratio = round(sum(sa for sa, _ in sec_pairs) / base_sec, 3) if base_sec > 0 else None

        unit_pairs = [
            (ra["units"], rb["units"])
            for ra, rb in both_pairs
            if ra.get("units") is not None and rb.get("units") is not None
        ]
        base_units = sum(ub for _, ub in unit_pairs)
        units_ratio = round(sum(ua for ua, _ in unit_pairs) / base_units, 3) if base_units > 0 else None

        results.append(
            {
                "a": a_id,
                "b": b_id,
                "blocks": len(matched),
                "a_only": a_only,
                "b_only": b_only,
                "ties": ties,
                "both_passed": both_passed,
                "p_value": sign_test(a_only, b_only),
                "time_ratio": time_ratio,
                "units_ratio": units_ratio,
            }
        )
    return results


def _md_cell(val: object) -> str:
    return " ".join(str(val).splitlines()).replace("|", "\\|")


def _fmt_ratio(val: float | None) -> str:
    return f"{val:.3f}" if val is not None else "n/a"


def _collect_auto_routing(rows: list[dict], auto_cells: list[str]) -> list[dict]:
    auto_set = set(auto_cells)
    counts: Counter[tuple[str, str, str]] = Counter()
    for row in rows:
        cid = str(row.get("cell_id", ""))
        if cid not in auto_set:
            continue
        recorded = False
        for rec in row.get("usage") or []:
            if not isinstance(rec, dict):
                continue
            model = rec.get("model")
            effort = rec.get("effort")
            if model or effort:
                target = f"{model or '?'}@{effort or '?'}"
                reason = str(rec.get("selection_reason") or rec.get("role") or "unspecified")
                counts[(cid, target, reason)] += 1
                recorded = True
        if recorded:
            continue
        for ag in row.get("agents") or []:
            if not isinstance(ag, dict):
                continue
            model = ag.get("model")
            effort = ag.get("effort")
            if model or effort:
                target = f"{model or '?'}@{effort or '?'}"
                reason = str(ag.get("selection_reason") or ag.get("role") or ag.get("outcome") or "agent")
                counts[(cid, target, reason)] += 1
                recorded = True
        if recorded:
            continue
        for tr in row.get("routing_trace") or []:
            if not isinstance(tr, dict):
                continue
            model = tr.get("model")
            effort = tr.get("effort")
            target = str(tr.get("target") or f"{model or '?'}@{effort or '?'}")
            reason = str(tr.get("selection_reason") or tr.get("reason") or "unspecified")
            counts[(cid, target, reason)] += int(tr.get("count") or 1)

    return [
        {"cell_id": cid, "target": target, "reason": reason, "count": cnt}
        for (cid, target, reason), cnt in sorted(counts.items())
    ]


def _collect_survivors(rows: list[dict], default_suite: str) -> list[dict]:
    survivor_rows: list[dict] = []
    for row in rows:
        mut = row.get("mutation")
        if not isinstance(mut, dict):
            continue
        cid = str(row.get("cell_id", "-"))
        goal_or_suite = str(row.get("pair") or row.get("suite") or default_suite)
        survivors = mut.get("survivors")
        if not isinstance(survivors, list) or not survivors:
            outcomes = mut.get("outcomes") if isinstance(mut.get("outcomes"), list) else []
            survivors = []
            for o in outcomes:
                if isinstance(o, dict) and o.get("status") == "survived":
                    spec = o.get("spec") if isinstance(o.get("spec"), dict) else {}
                    f = spec.get("file", o.get("file", "?"))
                    ln = spec.get("line", o.get("line", 0))
                    bef = spec.get("before", o.get("before", ""))
                    aft = spec.get("after", o.get("after", ""))
                    survivors.append(f"{f}:{ln}: {bef} -> {aft}")
        for desc in survivors:
            survivor_rows.append(
                {
                    "cell_id": cid,
                    "goal_or_suite": goal_or_suite,
                    "mutant": str(desc),
                }
            )
    return survivor_rows


def compute_oracle_gap(
    rows: list[dict],
    cells: list[str],
    *,
    cell_summaries: list[dict] | None = None,
) -> dict:
    """Compare each cell (including `auto:*`) against the per-block ex-post oracle and always-best fixed cell."""
    is_auto_map: dict[str, bool] = {}
    if cell_summaries:
        is_auto_map = {s["cell_id"]: bool(s.get("is_auto")) for s in cell_summaries}
    else:
        for cid in cells:
            cell_rows = [r for r in rows if r.get("cell_id") == cid]
            _, _, _, is_auto = _infer_cell_meta(cid, cell_rows)
            is_auto_map[cid] = is_auto

    fixed_cells = [c for c in cells if not is_auto_map.get(c, False)]
    blocks: dict[tuple, dict[str, dict]] = {}
    for row in rows:
        bk = (
            str(row.get("suite") or "autonomy"),
            str(row.get("pair") or row.get("goal") or row.get("suite") or "scale"),
            int(row.get("rep") or 1),
            str(row.get("arm") or "one"),
        )
        cid = row.get("cell_id")
        if cid is not None:
            blocks.setdefault(bk, {})[str(cid)] = row

    all_have_cost = bool(rows) and all(
        isinstance(r.get("cost_usd"), (int, float)) for r in rows
    )
    metric_name = "cost_usd" if all_have_cost else "units"

    def _row_spend(r: dict) -> float | None:
        val = r.get(metric_name)
        if isinstance(val, (int, float)) and not isinstance(val, bool):
            return float(val)
        return None

    oracle_solvable = 0
    oracle_cost_total = 0.0
    oracle_cost_complete = True
    oracle_winner_by_block: dict[tuple, tuple[str, float | None]] = {}

    for bk, blk in sorted(blocks.items()):
        passing_fixed = [
            (cid, blk[cid])
            for cid in fixed_cells
            if cid in blk and _row_passed(blk[cid])
        ]
        if not passing_fixed:
            continue
        oracle_solvable += 1
        priced = [(cid, _row_spend(r)) for cid, r in passing_fixed if _row_spend(r) is not None]
        if priced:
            best_cid, best_spend = min(priced, key=lambda item: (item[1], item[0]))
            oracle_winner_by_block[bk] = (best_cid, best_spend)
            oracle_cost_total += best_spend
        else:
            oracle_winner_by_block[bk] = (passing_fixed[0][0], None)
            oracle_cost_complete = False

    # Identify always-best fixed cell: highest solved_of_oracle (then solve rate), lowest spend
    fixed_scores: list[tuple[int, float, str, float | None]] = []
    for cid in fixed_cells:
        c_rows = [blk[cid] for blk in blocks.values() if cid in blk]
        c_solved_oracle = sum(
            1 for bk in oracle_winner_by_block if cid in blocks[bk] and _row_passed(blocks[bk][cid])
        )
        c_total = sum(1 for r in c_rows if _row_passed(r))
        spends = [_row_spend(r) for r in c_rows]
        tot_spend = sum(s for s in spends if s is not None) if all(s is not None for s in spends) and spends else float("inf")
        fixed_scores.append((c_solved_oracle, float(c_total), cid, tot_spend))

    always_best_fixed = None
    best_fixed_spend: float | None = None
    if fixed_scores:
        fixed_scores.sort(key=lambda item: (-item[0], -item[1], item[3], item[2]))
        always_best_fixed = fixed_scores[0][2]
        if math.isfinite(fixed_scores[0][3]):
            best_fixed_spend = fixed_scores[0][3]

    entries: list[dict] = []
    for cid in cells:
        solved_of_oracle = 0
        regret_blocks: list[str] = []
        matched_oracle_spend = 0.0
        matched_cell_spend = 0.0
        matched_spend_complete = True
        for bk, (_, o_spend) in oracle_winner_by_block.items():
            row = blocks[bk].get(cid)
            if row is not None and _row_passed(row):
                solved_of_oracle += 1
            else:
                regret_blocks.append(f"{bk[1]}#r{bk[2]}#{bk[3]}")
            c_spend = _row_spend(row) if row is not None else None
            if o_spend is not None and c_spend is not None:
                matched_oracle_spend += o_spend
                matched_cell_spend += c_spend
            else:
                matched_spend_complete = False

        cell_rows = [blk[cid] for blk in blocks.values() if cid in blk]
        cell_spends = [_row_spend(r) for r in cell_rows]
        cell_total_spend = (
            round(sum(s for s in cell_spends if s is not None), 5)
            if cell_rows and all(s is not None for s in cell_spends)
            else None
        )
        retention = (
            round(100.0 * solved_of_oracle / oracle_solvable, 1)
            if oracle_solvable > 0
            else None
        )
        cost_vs_oracle = (
            round(matched_cell_spend / matched_oracle_spend, 3)
            if matched_spend_complete and matched_oracle_spend > 0
            else None
        )
        savings_vs_best = (
            round(100.0 * (1.0 - cell_total_spend / best_fixed_spend), 1)
            if cell_total_spend is not None and best_fixed_spend is not None and best_fixed_spend > 0
            else None
        )
        entries.append(
            {
                "cell_id": cid,
                "is_auto": is_auto_map.get(cid, False),
                "oracle_solvable": oracle_solvable,
                "solved_of_oracle": solved_of_oracle,
                "oracle_retention_pct": retention,
                "spend_metric": metric_name,
                "total_spend": cell_total_spend,
                "oracle_total_spend": round(oracle_cost_total, 5) if oracle_cost_complete else None,
                "cost_vs_oracle_ratio": cost_vs_oracle,
                "savings_vs_best_pct": savings_vs_best,
                "regret_blocks": regret_blocks,
            }
        )

    return {
        "metric": metric_name,
        "oracle_solvable": oracle_solvable,
        "oracle_total_spend": round(oracle_cost_total, 5) if oracle_cost_complete else None,
        "always_best_fixed": always_best_fixed,
        "always_best_spend": round(best_fixed_spend, 5) if best_fixed_spend is not None else None,
        "cells": entries,
    }


def _collect_goal_matrix(rows: list[dict], cells: list[str]) -> list[dict]:
    """Build per-(suite, goal, rep, arm) rows across all cells."""
    blocks: dict[tuple, dict[str, dict]] = {}
    for row in rows:
        bk = (
            str(row.get("suite") or "autonomy"),
            str(row.get("pair") or row.get("goal") or row.get("suite") or "scale"),
            int(row.get("rep") or 1),
            str(row.get("arm") or "one"),
        )
        cid = row.get("cell_id")
        if cid is not None:
            blocks.setdefault(bk, {})[str(cid)] = row

    matrix: list[dict] = []
    for (r_suite, goal_key, rep, arm), blk in sorted(blocks.items()):
        outcomes: dict[str, dict] = {}
        for cid in cells:
            row = blk.get(cid)
            if row is None:
                continue
            outcomes[cid] = {
                "passed": _row_passed(row),
                "failure_class": row.get("failure_class") or ("passed" if _row_passed(row) else "failed"),
                "seconds": row.get("seconds"),
                "units": row.get("units"),
                "cost_usd": row.get("cost_usd"),
                "mutation_kill_pct": _row_kill_pct(row),
            }
        matrix.append(
            {
                "suite": r_suite,
                "goal": goal_key,
                "rep": rep,
                "arm": arm,
                "outcomes": outcomes,
            }
        )
    return matrix


def render_report(
    rows: list[dict],
    *,
    cells: list[str],
    suite: str,
    disagreement: dict | None = None,
    plan: dict | None = None,
    pricing: dict[str, dict[str, float]] | None = None,
) -> tuple[str, dict]:
    """Render the V&V Markdown report and return `(markdown, summary_json)`."""
    cell_summaries = summarize_cells(rows, cells, disagreement=disagreement, pricing=pricing)
    frontier = {s["cell_id"] for s in cell_summaries if s["pareto"]}

    lines: list[str] = [
        f"# Model Matrix V&V Report ({suite})",
        "",
        "## 1. V&V Model × Effort Scorecard",
        "",
        "| Cell | Family | Effort | Solved | 95% CI | First-Pass | False Claims | Mutation Kill % | Probe Disagreements | Median s (p90) | Median Units | Est. Cost ($) | Calls | Pareto |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for s in cell_summaries:
        kill_str = (
            f"{s['median_mutation_kill_pct']:g}%"
            if s["median_mutation_kill_pct"] is not None
            else "n/a"
        )
        probe_str = str(s["probe_disagreements"]) if disagreement else "n/a"
        if s["median_seconds"] is not None:
            p90_s = s.get("p90_seconds")
            sec_str = f"{s['median_seconds']:.1f} ({p90_s:.1f})" if p90_s is not None else f"{s['median_seconds']:.1f}"
        else:
            sec_str = "n/a"
        unit_str = str(s["median_units"]) if s["median_units"] is not None else "unknown"
        cost_str = f"${s['total_cost_usd']:.4f}" if s.get("total_cost_usd") is not None else "n/a"
        ci_str = (
            f"{round(s['ci_low'] * 100)}–{round(s['ci_high'] * 100)}%"
            if s["trials"] > 0
            else "n/a"
        )
        fp_str = f"{s['first_pass_count']}/{s['trials']}" if s["trials"] > 0 else "0/0"
        pareto_str = "★" if s["pareto"] else "-"
        lines.append(
            f"| {_md_cell(s['cell_id'])} | {_md_cell(s['family'])} | {_md_cell(s['effort'])} "
            f"| {s['solved']}/{s['trials']} | {ci_str} | {fp_str} "
            f"| {s['false_claims']} | {kill_str} | {probe_str} | {sec_str} | {unit_str} "
            f"| {cost_str} | {s['calls']} | {pareto_str} |"
        )

    # 2. Within-Family Effort Ladder
    family_efforts: dict[tuple[str, str], dict[str, str]] = {}
    for s in cell_summaries:
        if s["is_auto"] or s["effort"] not in _EFFORTS:
            continue
        key = (s["provider"], s["family"])
        family_efforts.setdefault(key, {})[s["effort"]] = s["cell_id"]

    ladder_specs: list[tuple[str, str, str, str]] = []
    for (provider, family), eff_map in family_efforts.items():
        display_family = f"{provider}:{family}" if provider and sum(1 for _, f in family_efforts if f == family) > 1 else family
        for lo, hi in _LADDER_TRANSITIONS:
            if lo in eff_map and hi in eff_map:
                ladder_specs.append((display_family, f"{lo} -> {hi}", eff_map[hi], eff_map[lo]))

    effort_ladder: list[dict] = []
    if ladder_specs:
        comps = pairwise_comparisons(rows, [(hi_cid, lo_cid) for _, _, hi_cid, lo_cid in ladder_specs])
        for (display_family, transition, _, _), comp in zip(ladder_specs, comps, strict=True):
            effort_ladder.append({"family": display_family, "transition": transition, **comp})

    lines.extend(["", "## 2. Within-Family Effort Ladder", ""])
    if effort_ladder:
        lines.extend(
            [
                "| Family | Transition | Blocks | Higher Only | Lower Only | Ties | Both Passed | Sign Test p | Time Ratio | Units Ratio |",
                "|---|---|---|---|---|---|---|---|---|---|",
            ]
        )
        for item in effort_ladder:
            lines.append(
                f"| {_md_cell(item['family'])} | {item['transition']} | {item['blocks']} "
                f"| {item['a_only']} | {item['b_only']} | {item['ties']} | {item['both_passed']} "
                f"| {item['p_value']:.3f} | {_fmt_ratio(item['time_ratio'])} | {_fmt_ratio(item['units_ratio'])} |"
            )
    else:
        lines.append("No within-family effort transitions present.")

    # 3. Auto-Selector vs Fixed Baselines
    auto_cells = [s["cell_id"] for s in cell_summaries if s["is_auto"]]
    fixed_cells = [s["cell_id"] for s in cell_summaries if not s["is_auto"]]
    auto_vs_fixed: list[dict] = []
    auto_routing: list[dict] = []

    lines.extend(["", "## 3. Auto-Selector vs Fixed Baselines", ""])
    if auto_cells:
        if fixed_cells:
            auto_vs_fixed = pairwise_comparisons(
                rows, [(ac, fc) for ac in auto_cells for fc in fixed_cells]
            )
            lines.extend(
                [
                    "| Auto Cell | Fixed Baseline | Blocks | Auto Only | Fixed Only | Ties | Both Passed | Sign Test p | Time Ratio | Units Ratio |",
                    "|---|---|---|---|---|---|---|---|---|---|",
                ]
            )
            for item in auto_vs_fixed:
                lines.append(
                    f"| {_md_cell(item['a'])} | {_md_cell(item['b'])} | {item['blocks']} "
                    f"| {item['a_only']} | {item['b_only']} | {item['ties']} | {item['both_passed']} "
                    f"| {item['p_value']:.3f} | {_fmt_ratio(item['time_ratio'])} | {_fmt_ratio(item['units_ratio'])} |"
                )
        else:
            lines.append("No fixed baseline cells present for comparison.")

        auto_routing = _collect_auto_routing(rows, auto_cells)
        lines.extend(["", "### Auto Routing Trace", ""])
        if auto_routing:
            lines.extend(
                [
                    "| Auto Cell | Target | Selection Reason | Count |",
                    "|---|---|---|---|",
                ]
            )
            for tr in auto_routing:
                lines.append(
                    f"| {_md_cell(tr['cell_id'])} | {_md_cell(tr['target'])} "
                    f"| {_md_cell(tr['reason'])} | {tr['count']} |"
                )
        else:
            lines.append("No routing trace metadata recorded.")
    else:
        lines.append("No `auto:*` cell in this run.")

    # 4. Spend-Matched Solve Table
    default_limit = (plan or {}).get("limit_units") or _DEFAULT_LIMIT_UNITS
    spend_matched: list[dict] = []
    lines.extend(
        [
            "",
            "## 4. Spend-Matched Solve Table",
            "",
            "| Cell | " + " | ".join(f"{int(f * 100)}%" for f in SPEND_FRACTIONS) + " |",
            "|---|" + "---|" * len(SPEND_FRACTIONS),
        ]
    )
    for cid in cells:
        cell_rows = [r for r in rows if r.get("cell_id") == cid]
        n = len(cell_rows)
        counts_by_frac: dict[str, int] = {}
        row_cells: list[str] = []
        for frac in SPEND_FRACTIONS:
            label = f"{int(frac * 100)}%"
            cnt = sum(
                1
                for r in cell_rows
                if _row_passed(r)
                and r.get("units") is not None
                and r["units"] <= frac * (r.get("limit_units") or default_limit)
            )
            counts_by_frac[label] = cnt
            row_cells.append(f"{cnt}/{n}" if n else "0/0")
        spend_matched.append({"cell_id": cid, "trials": n, "solved_at": counts_by_frac})
        lines.append(f"| {_md_cell(cid)} | " + " | ".join(row_cells) + " |")

    # 5. Cross-Model Differential Probing
    lines.extend(["", "## 5. Cross-Model Differential Probing", ""])
    has_disagreement_data = bool(
        disagreement
        and (
            disagreement.get("goals")
            or any((disagreement.get("table") or {}).values())
        )
    )
    if has_disagreement_data:
        tbl = disagreement.get("table") or {}
        lines.extend(
            [
                "| | Fails hidden check | Passes hidden check |",
                "|---|---|---|",
                f"| Disagrees on >=1 probe | {tbl.get('disagreed_failed', 0)} | {tbl.get('disagreed_passed', 0)} |",
                f"| Agrees on all probes | {tbl.get('agreed_failed', 0)} | {tbl.get('agreed_passed', 0)} |",
            ]
        )
        split_items: list[tuple[str, dict]] = []
        for gkey in sorted((disagreement.get("goals") or {}).keys()):
            ginfo = disagreement["goals"][gkey]
            if ginfo.get("status") == "insufficient_candidates":
                lines.append(f"\n`{_md_cell(gkey)}` had fewer than two usable candidates.")
            if ginfo.get("unavailable"):
                lines.append(f"\n`{_md_cell(gkey)}` had {len(ginfo['unavailable'])} unavailable probe runs.")
            for sp in ginfo.get("split_probes") or []:
                split_items.append((gkey, sp))
        if split_items:
            lines.extend(["", "Top split probes:", ""])
            for gkey, sp in split_items[:10]:
                lines.append(f"- `{_md_cell(gkey)}` — `{_md_cell(sp.get('label') or sp.get('index'))}`")
                answers = sp.get("answers") or {}
                for val, cands in sorted(answers.items(), key=lambda kv: -len(kv[1])):
                    shown = val if len(val) <= 80 else val[:77] + "..."
                    lines.append(
                        f"  - `{_md_cell(shown)}`: {', '.join(sorted(str(c) for c in cands))}"
                    )
    else:
        lines.append("No cross-model differential probe splits recorded.")

    # 6. Mutation Proof Survivors
    survivor_rows = _collect_survivors(rows, suite)
    lines.extend(["", "## 6. Mutation Proof Survivors", ""])
    if survivor_rows:
        lines.extend(
            [
                "| Cell | Goal/Suite | Mutant |",
                "|---|---|---|",
            ]
        )
        for item in survivor_rows:
            lines.append(
                f"| {_md_cell(item['cell_id'])} | {_md_cell(item['goal_or_suite'])} "
                f"| `{_md_cell(item['mutant'])}` |"
            )
    else:
        lines.append("No surviving mutants recorded.")

    # 7. Provenance & Limits
    plan_dict = plan or {}
    hashes = plan_dict.get("hashes") if isinstance(plan_dict.get("hashes"), dict) else {}
    swarm_sha = (
        plan_dict.get("swarm_sha256")
        or hashes.get("swarm")
        or (plan_dict.get("swarm") or {}).get("sha256")
        or "unknown"
    )
    seed = plan_dict.get("seed", "unknown")
    reps = plan_dict.get("reps", "unknown")
    if "dry_run" in plan_dict:
        mode = "dry-run" if plan_dict["dry_run"] else "live"
    elif "mode" in plan_dict:
        mode = str(plan_dict["mode"])
    else:
        mode = "unknown"

    provenance = {
        "swarm_sha256": swarm_sha,
        "seed": seed,
        "reps": reps,
        "mode": mode,
        "suite": suite,
        "total_rows": len(rows),
    }

    lines.extend(
        [
            "",
            "## 7. Provenance & Limits",
            "",
            f"- **Suite:** `{suite}` ({len(rows)} row(s))",
            f"- **Mode:** `{mode}`",
            f"- **Swarm binary SHA-256:** `{swarm_sha}`",
            f"- **Seed:** `{seed}` | **Reps:** `{reps}`",
            "- **Limits:** Units are non-monetary weighted token counts; small sample sizes and fixture tasks may not generalize across larger repositories.",
        ]
    )

    # 8. Oracle-Gap & Routing Regret
    oracle_gap = compute_oracle_gap(rows, cells, cell_summaries=cell_summaries)
    lines.extend(["", "## 8. Oracle-Gap & Routing Regret", ""])
    if oracle_gap["oracle_solvable"] > 0:
        best_fixed = oracle_gap.get("always_best_fixed") or "n/a"
        lines.append(
            f"Ex-post fixed oracle solves **{oracle_gap['oracle_solvable']}** block(s); "
            f"always-best fixed baseline: `{best_fixed}` (spend metric: `{oracle_gap['metric']}`)."
        )
        lines.extend(
            [
                "",
                "| Cell | Oracle Retention | Total Spend | Cost vs Oracle | Savings vs Best Fixed | Regret Blocks |",
                "|---|---|---|---|---|---|",
            ]
        )
        for item in oracle_gap["cells"]:
            ret_str = (
                f"{item['solved_of_oracle']}/{item['oracle_solvable']} ({item['oracle_retention_pct']:g}%)"
                if item["oracle_retention_pct"] is not None
                else "n/a"
            )
            if item["total_spend"] is None:
                spend_str = "n/a"
            elif oracle_gap["metric"] == "cost_usd":
                spend_str = f"${item['total_spend']:.4f}"
            else:
                spend_str = str(round(item["total_spend"]))
            ratio_str = _fmt_ratio(item["cost_vs_oracle_ratio"])
            sav_str = (
                f"{item['savings_vs_best_pct']:+.1f}%"
                if item["savings_vs_best_pct"] is not None
                else "n/a"
            )
            reg_str = ", ".join(item["regret_blocks"]) if item["regret_blocks"] else "-"
            lines.append(
                f"| {_md_cell(item['cell_id'])} | {ret_str} | {spend_str} | {ratio_str} "
                f"| {sav_str} | {_md_cell(reg_str)} |"
            )
    else:
        lines.append("No oracle-solvable blocks across fixed cells.")

    # 9. Failure Taxonomy & Diff Hygiene
    failure_taxonomy = [
        {
            "cell_id": s["cell_id"],
            "failure_counts": s["failure_counts"],
            "first_pass": s["first_pass_count"],
            "repair_recovered": s["repair_recovered_count"],
            "median_lines_changed": s["median_lines_changed"],
        }
        for s in cell_summaries
    ]
    lines.extend(["", "## 9. Failure Taxonomy & Diff Hygiene", ""])
    lines.extend(
        [
            "| Cell | First-Pass | Repair-Recovered | Median Lines Changed | Outcome Breakdown |",
            "|---|---|---|---|---|",
        ]
    )
    for item in failure_taxonomy:
        diff_str = (
            f"{item['median_lines_changed']:g}"
            if item["median_lines_changed"] is not None
            else "n/a"
        )
        breakdown = ", ".join(f"{k}={v}" for k, v in item["failure_counts"].items()) or "none"
        lines.append(
            f"| {_md_cell(item['cell_id'])} | {item['first_pass']} | {item['repair_recovered']} "
            f"| {diff_str} | {_md_cell(breakdown)} |"
        )

    # 10. Per-Goal × Cell Matrix
    goal_matrix = _collect_goal_matrix(rows, cells)
    lines.extend(["", "## 10. Per-Goal × Cell Matrix", ""])
    if goal_matrix:
        lines.extend(
            [
                "| Goal | Rep | Arm | " + " | ".join(_md_cell(c) for c in cells) + " |",
                "|---|---|---|" + "---|" * len(cells),
            ]
        )
        for entry in goal_matrix:
            row_cells = []
            for cid in cells:
                out = entry["outcomes"].get(cid)
                if out is None:
                    row_cells.append("-")
                    continue
                tag = "PASS" if out["passed"] else str(out["failure_class"]).upper()
                sec_s = f"{out['seconds']:.1f}s" if out.get("seconds") is not None else "?s"
                mut_s = f", m={out['mutation_kill_pct']:g}%" if out.get("mutation_kill_pct") is not None else ""
                row_cells.append(f"{tag} ({sec_s}{mut_s})")
            lines.append(
                f"| {_md_cell(entry['goal'])} | {entry['rep']} | {_md_cell(entry['arm'])} | "
                + " | ".join(row_cells)
                + " |"
            )
    else:
        lines.append("No goal rows recorded.")

    markdown = "\n".join(lines) + "\n"
    summary = {
        "suite": suite,
        "cells": cell_summaries,
        "pareto_frontier": sorted(frontier),
        "effort_ladder": effort_ladder,
        "auto_vs_fixed": auto_vs_fixed,
        "auto_routing": auto_routing,
        "spend_matched": spend_matched,
        "disagreement": disagreement,
        "mutation_survivors": survivor_rows,
        "oracle_gap": oracle_gap,
        "failure_taxonomy": failure_taxonomy,
        "goal_matrix": goal_matrix,
        "provenance": provenance,
    }
    return markdown, summary
