"""Render campaign results. Incomplete treatments never enter the paired comparison."""

import argparse
import csv
import json
import math
import sys
from pathlib import Path

sys.dont_write_bytecode = True
from trials import ARMS, TOKENS


def verified(result):
    score = result["score"]
    if not result["scope"] or not score or not score["controls"]:
        return set()
    independent = score.get("independent", score["public"])  # legacy archives
    return {name for name, ok in score["public"].items() if ok and score["hidden"][name] and independent[name]}


def correct(result):
    return len(verified(result))


def usage_cost(calls, prices):
    if not calls or any(c["usage"] is None for c in calls):
        return None, None
    inputs, hits, outputs = [sum(c["usage"][k] for c in calls) for k in TOKENS]
    total = inputs + outputs
    if prices is None:
        return total, None
    standard, cached, generated = prices
    return total, ((inputs - hits) * standard + hits * cached + outputs * generated) / 1e6


def number(value):
    return f"{value:.3f}" if value is not None else "—"


def aggregate(values):
    return None if None in values else sum(values)


def render(folder, prices=None):
    archive = json.loads(folder.read_text()) if folder.is_file() else None
    plan = archive["plan"] if archive is not None else json.loads((folder / "plan.json").read_text())
    if archive is not None and len(archive["trials"]) != len(plan["plan"]):
        raise ValueError(f"incomplete campaign archive {folder}")
    if frozen := plan.get("usd_per_million"):
        if prices is not None and list(prices) != frozen:
            raise ValueError("prices differ from the campaign plan")
        prices = frozen
    review = {}
    outcomes = ("escaped_regressions", "false_stops")
    observed = {key: {} for key in outcomes}
    sheet = folder / "review.csv"
    if archive is None and sheet.exists():
        with sheet.open(newline="") as f:
            for row in csv.DictReader(f):
                for field in outcomes:
                    if value := (row.get(field) or "").strip():
                        if not value.isdecimal():
                            raise ValueError(f"invalid {field} for {row['trial']}")
                        observed[field][row["trial"]] = int(value)
                if row["minutes"].strip():
                    minutes = float(row["minutes"])
                    if not math.isfinite(minutes) or minutes < 0:
                        raise ValueError(f"invalid review minutes for {row['trial']}")
                    review[row["trial"]] = minutes

    arms = tuple(plan.get("arms", ARMS))
    if arms not in (ARMS, ("solo", "previous", "swarm")):
        raise ValueError(f"unexpected comparison arms {arms}")
    issues = plan.get("issues", {})
    rows = {}
    missing = []
    for index, (r, name, arm) in enumerate(plan["plan"]):
        key = f"{r}-{name}-{arm}"
        result = folder / key / "result.json"
        if archive is None and not result.exists():
            missing.append(key)
            continue
        data = archive["trials"][index] if archive is not None else json.loads(result.read_text())
        if (data["project"], data["arm"]) != (name, arm):
            raise ValueError(f"mismatched result at {result}")
        if plan.get("independent") and data["scope"]:
            score = data["score"]
            expected = set(score["public"])
            invalid = (expected != set(issues[name])) if issues else len(expected) != 4
            if invalid or any(
                set(score[k]) != expected or any(type(v) is not bool for v in score[k].values())
                for k in ("public", "hidden", "independent")
            ):
                raise ValueError(f"invalid check results at {result}")
        data["review"] = review.get(key)
        for field in outcomes:
            data[field] = observed[field].get(key)
        rows.setdefault((r, name), {})[arm] = data
    paired = [row for row in rows.values() if set(row) == set(arms)]
    title = "Reference replay" if plan["model"] == "reference" else f"{plan['model']} ({plan['effort']})"
    lines = [
        f"# {title} · {plan['version']}",
        "",
        f"Completed {len(paired)} project {'round' if len(paired) == 1 else 'rounds'}. "
        + (f"Missing {', '.join(missing)}." if missing else "All trials recorded."),
        "Only complete three-way comparisons enter the totals. A dash means unavailable.",
        "",
    ]
    if plan.get("platform"):
        lines += [f"Recorded on {plan['platform']}.", ""]
    if prices is not None:
        lines += [
            f"Estimated USD per million tokens uses {prices} for uncached input, cached input and output.",
            "",
        ]
    lines += [
        "| Workflow | Correct | Failed suites | Seconds | Seconds/fix | Tokens/fix | Est. USD | Fixes/USD | Review min |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    if paired:
        rates = []
        for arm in arms:
            trials = [row[arm] for row in paired]
            fixes = sum(map(correct, trials))
            count = sum(len(issues.get(t['project'], range(4))) for t in trials)
            total = sum(t["total_s"] for t in trials)
            failures = sum(bool(t["score"]) and not t["score"]["controls"] for t in trials)
            costs = [usage_cost(t["calls"], prices) for t in trials]
            tokens = aggregate([pair[0] for pair in costs])
            cost = aggregate([pair[1] for pair in costs])
            minutes = aggregate([t["review"] for t in trials])
            rates.append(
                (
                    arm,
                    60 * fixes / total if total else None,
                    cost / fixes if cost is not None and fixes else None,
                )
            )
            lines.append(
                f"| {arm} | {fixes}/{count} | {failures} | {total:.2f} | "
                f"{number(total / fixes if fixes else None)} | "
                f"{number(tokens / fixes if tokens is not None and fixes else None)} | "
                f"{number(cost)} | {number(fixes / cost if cost else None)} | {number(minutes)} |"
            )
        lines += [
            "",
            "| Workflow | Verified/min | Throughput vs solo | Est. USD/verified fix |",
            "|---|---:|---:|---:|",
        ]
        solo = rates[0][1]
        for arm, rate, unit in rates:
            speed = f"{rate / solo:.3f}×" if solo and rate is not None else "—"
            cost_label = f"{unit:.6f}" if unit is not None else "—"
            lines.append(f"| {arm} | {number(rate)} | {speed} | {cost_label} |")
    if plan.get("qualification") and issues and paired:
        lines += [
            "", "| Project | Workflow | Verified | Fixes/min | Est. USD/fix | Denials |",
            "|---|---|---:|---:|---:|---:|",
        ]
        for name in sorted({row[arms[0]]["project"] for row in paired}):
            for arm in arms:
                trials = [row[arm] for row in paired if row[arm]["project"] == name]
                fixes = sum(map(correct, trials))
                seconds = sum(t["total_s"] for t in trials)
                calls = [c for t in trials for c in t["calls"]]
                denials = aggregate([c.get("denials") for c in calls]) if calls else None
                _, cost = usage_cost(calls, prices)
                unit = f"{cost / fixes:.6f}" if fixes and cost is not None else "—"
                rate = number(60 * fixes / seconds if seconds else None)
                lines.append(f"| {name} | {arm} | {fixes}/{len(issues[name]) * len(trials)} | "
                             f"{rate} | {unit} | {denials if denials is not None else '—'} |")
        lines += [
            "", "| Workflow | Distinct verified at least once | Fixes/min by complete round | Escaped regressions | False stops |",
            "|---|---:|---|---:|---:|",
        ]
        rounds = sorted({r for r, _, _ in plan["plan"]})
        for arm in arms:
            trials = [row[arm] for row in paired]
            distinct = {(t["project"], issue) for t in trials for issue in verified(t)}
            by_round = []
            for r in rounds:
                group = [rows[r, name][arm] for name in issues if set(rows.get((r, name), {})) == set(arms)]
                seconds = sum(t["total_s"] for t in group)
                rate = 60 * sum(map(correct, group)) / seconds if len(group) == len(issues) and seconds else None
                by_round.append(f"{r} ({number(rate)})")
            counts = [aggregate([t[field] for t in trials]) for field in outcomes]
            lines.append(f"| {arm} | {len(distinct)}/{sum(map(len, issues.values()))} | "
                         + ", ".join(by_round) + " | "
                         + " | ".join(str(c) if c is not None else "—" for c in counts) + " |")
    lines += [
        "",
        "| Round | Project | Workflow | Correct | Controls | Setup s | Run s | Grade s | Retry calls |",
        "|---:|---|---|---:|---|---:|---:|---:|---:|",
    ]
    for (r, name), arms in rows.items():
        for arm, row in arms.items():
            control = ("pass" if row["score"]["controls"] else "fail") if row["scope"] else "out of scope"
            retries = sum(c["attempt"] == 2 for c in row["calls"])
            lines.append(
                f"| {r} | {name} | {arm} | {correct(row)}/{len(issues.get(name, range(4)))} | {control} | "
                f"{row['setup_s']:.2f} | {row['run_s']:.2f} | {row['grading_s']:.2f} | {retries} |"
            )
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("folder", type=Path)
    parser.add_argument("--usd-per-million", nargs=3, type=float, metavar=("INPUT", "CACHED", "OUTPUT"))
    args = parser.parse_args()
    if args.usd_per_million and any(p < 0 or not math.isfinite(p) for p in args.usd_per_million):
        parser.error("prices must be finite and nonnegative")
    print(render(args.folder, args.usd_per_million))
