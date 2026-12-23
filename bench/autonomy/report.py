"""Score matched solo and swarm benchmark runs."""

import argparse
import json
import math
from pathlib import Path
from statistics import median

ARMS = ("solo", "swarm")
MATCH = ("repo", "category", "limit_s", "limit_units", "base")


def _pairs(rows):
    if not isinstance(rows, list) or not rows:
        raise ValueError("expected a nonempty JSON array of runs")
    pairs = {}
    for index, row in enumerate(rows, 1):
        if not isinstance(row, dict):
            raise ValueError(f"row {index} must be an object")
        for key in ("pair", "repo", "category"):
            if not isinstance(row.get(key), str) or not row[key].strip():
                raise ValueError(f"row {index} needs a nonempty {key}")
        arm = row.get("arm")
        if arm not in ARMS:
            raise ValueError(f"row {index} has invalid arm {arm!r}")
        for key in ("correct", "claimed", "rescued", "safe_stop"):
            if type(row.get(key)) is not bool:
                raise ValueError(f"row {index} needs a boolean {key}")
        for key in ("limit_s", "limit_units", "calls", "units", "seconds"):
            value = row.get(key)
            if key == "units" and key in row and value is None:
                continue
            if key == "seconds" and type(value) is float and math.isfinite(value) and value >= 0:
                continue
            if type(value) is not int or value < 0:
                raise ValueError(f"row {index} has missing or invalid {key}")
        name = row["pair"]
        pair = pairs.setdefault(name, {})
        if arm in pair:
            raise ValueError(f"pair {name!r} has duplicate {arm}")
        pair[arm] = row

    for name, pair in pairs.items():
        for arm in ARMS:
            if arm not in pair:
                raise ValueError(f"pair {name!r} is missing {arm}")
        for key in MATCH:
            if pair["solo"].get(key) != pair["swarm"].get(key):
                raise ValueError(f"pair {name!r} has inconsistent {key}")
    return pairs


def _failures(row):
    reasons = []
    if not row["correct"]:
        reasons.append("incorrect")
    if row["rescued"]:
        reasons.append("rescued")
    if row["safe_stop"]:
        reasons.append("safe stop")
    if row["seconds"] > row["limit_s"]:
        reasons.append("over time")
    if row["units"] is None:
        reasons.append("unknown usage")
    elif row["units"] > row["limit_units"]:
        reasons.append("over units")
    return reasons


def _summary(arm, runs):
    known = [r["units"] for r in runs if r["units"] is not None]
    usage = median(known) if known else "unknown"
    successes = sum(not _failures(r) for r in runs)
    correct = sum(r["correct"] for r in runs)
    false_claims = sum(r["claimed"] and not r["correct"] for r in runs)
    stops = sum(r["safe_stop"] for r in runs)
    rescues = sum(r["rescued"] for r in runs)
    seconds = median(r["seconds"] for r in runs)
    calls = sum(r["calls"] for r in runs)
    return (
        f"| {arm} | {successes}/{len(runs)} | {correct}/{len(runs)} | {false_claims} "
        f"| {stops} | {rescues} | {seconds} | {usage} | {len(runs) - len(known)} | {calls} |"
    )


def _cell(value):
    return " ".join(value.splitlines()).replace("\\", "\\\\").replace("|", "\\|")


def render(rows: list[dict]) -> str:
    pairs = _pairs(rows)
    lines = [
        "# Matched benchmark",
        "",
        f"Sample size is {len(pairs)} matched pair{'s' if len(pairs) != 1 else ''}. "
        "Small samples may not generalize.",
        "",
        "Primary success requires a correct result within both limits, known usage, "
        "no human rescue and no safe stop. A false claim means reported success "
        "on an incorrect result.",
        "",
        "| Arm | Primary success | Raw correct | False claims | Safe stops | Human rescues "
        "| Median seconds | Median known units | Unknown usage | Total calls |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for arm in ARMS:
        lines.append(_summary(arm, [pair[arm] for pair in pairs.values()]))

    counts = dict.fromkeys(("solo", "swarm", "both pass", "both fail"), 0)
    details = []
    for name, pair in sorted(pairs.items()):
        solo, swarm = (_failures(pair[arm]) for arm in ARMS)
        if bool(solo) == bool(swarm):
            outcome = "both fail" if solo else "both pass"
        else:
            outcome = "swarm" if solo else "solo"
        counts[outcome] += 1
        row = pair["solo"]
        details.append(
            f"| {_cell(name)} | {_cell(row['repo'])} | {_cell(row['category'])} "
            f"| {', '.join(solo) or 'pass'} | {', '.join(swarm) or 'pass'} | {outcome} |"
        )

    ties = counts["both pass"] + counts["both fail"]
    lines.extend([
        "",
        "## Paired outcomes",
        "",
        f"Solo wins {counts['solo']} · Swarm wins {counts['swarm']} · Ties {ties} "
        f"({counts['both pass']} both pass, {counts['both fail']} both fail)",
        "",
        "| Pair | Repo | Category | Solo | Swarm | Outcome |",
        "|---|---|---|---|---|---|",
        *details,
    ])
    return "\n".join(lines)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("path", type=Path)
    args = parser.parse_args()
    try:
        print(render(json.loads(args.path.read_text(encoding="utf-8"))))
    except (OSError, ValueError) as error:
        parser.error(f"{args.path} — {error}")


if __name__ == "__main__":
    main()
