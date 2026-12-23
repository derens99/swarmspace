"""Validate and summarize paired, anonymized observations from real developers."""

import argparse
import csv
import math
import re
from collections import defaultdict
from pathlib import Path

ACTIVE = ("setup", "checks", "supervision", "intervention", "conflicts", "review", "rework")
COUNTS = ("requested", "verified", "regressions", "rejected", "interventions")
TIME = (*ACTIVE, "onboarding", "elapsed")
FIELDS = ("participant", "pair", "backlog", "workflow", "order", *COUNTS,
          *TIME, "model_usd", "preference", "reason")
ARMS = ("usual", "swarm")


def read_records(stream):
    reader = csv.DictReader(stream)
    if tuple(reader.fieldnames or ()) != FIELDS:
        raise ValueError("Expected the columns in field-trial.csv in their original order")
    pairs = defaultdict(dict)
    seen = set()
    for row in reader:
        label = f"row {reader.line_num}"
        if None in row or None in row.values():
            raise ValueError(f"{label} has the wrong column count")
        for key in ("participant", "pair", "backlog"):
            if not re.fullmatch(r"[A-Za-z0-9_-]{1,48}", row[key]):
                raise ValueError(f"{label} needs an anonymous {key} code")
        arm = row["workflow"]
        if arm not in ARMS or row["order"] not in ("1", "2"):
            raise ValueError(f"{label} expects usual or swarm and order 1 or 2")
        if row["preference"] not in ("", *ARMS, "neither", "tie"):
            raise ValueError(f"{label} has invalid preference")
        pair = pairs[row["participant"], row["pair"]]
        ident = (row["participant"], row["backlog"])
        if ident in seen or arm in pair or any(row["order"] == r["order"] for r in pair.values()):
            raise ValueError(f"{label} repeats a backlog, workflow or order")
        seen.add(ident)
        for key in (*COUNTS, *TIME, "model_usd"):
            if not row[key].strip():
                row[key] = None
                continue
            try:
                value = (int if key in COUNTS else float)(row[key])
                if not math.isfinite(value) or value < 0:
                    raise ValueError
            except (ValueError, OverflowError):
                raise ValueError(f"{label} has invalid {key}") from None
            row[key] = value
        if row["requested"] == 0 or (None not in (row["requested"], row["verified"])
                                     and row["verified"] > row["requested"]):
            raise ValueError(f"{label} has inconsistent fix counts")
        minutes = [row[k] for k in ACTIVE]
        row["active"] = sum(minutes) if None not in minutes else None
        if None not in (row["active"], row["elapsed"]) and row["active"] > row["elapsed"]:
            raise ValueError(f"{label} has more active than elapsed minutes")
        pair[arm] = row
    return pairs


def show(value):
    return "—" if value is None else f"{value:g}"


def summarize(pairs):
    lines = [
        "# Developer field trial", "",
        "Minutes exclude onboarding. A dash means unavailable. Positive savings favor Swarmspace.",
        "", "| Participant | Pair | Workflow | Verified | Active | Active/fix | Elapsed | Review | Rework | Interventions | Regressions | Rejected | Model USD |",
        "|---|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    differences = []
    for (person, pair), rows in sorted(pairs.items()):
        for arm, r in sorted(rows.items(), key=lambda item: item[1]["order"]):
            fixes = r["verified"]
            per_fix = r["active"] / fixes if fixes and r["active"] is not None else None
            values = [r["active"], per_fix, *(r[k] for k in (
                "elapsed", "review", "rework", "interventions", "regressions", "rejected", "model_usd"))]
            lines.append(f"| {person} | {pair} | {arm} | {show(fixes)}/{show(r['requested'])} | "
                         + " | ".join(map(show, values)) + " |")
        if len(rows) < 2 or any(r[k] is None for r in rows.values()
                                for k in ("active", "requested", "verified", "regressions", "rejected")):
            continue
        baseline, swarm = (rows[k] for k in ARMS)
        saved = baseline["active"] - swarm["active"]
        extra = None if any(r["model_usd"] is None for r in rows.values()) else (
            swarm["model_usd"] - baseline["model_usd"])
        comparable = (swarm["verified"] > 0 and swarm["requested"] == baseline["requested"]
                      and swarm["verified"] >= baseline["verified"]
                      and swarm["regressions"] <= baseline["regressions"]
                      and swarm["rejected"] <= baseline["rejected"])
        hourly = 60 * extra / saved if comparable and saved > 0 and extra and extra > 0 else None
        differences.append(f"| {person} | {pair} | {show(saved)} | {show(extra)} | "
                           f"{'yes' if comparable else 'no'} | {show(hourly)} |")
    lines += ["", f"{len(differences)} of {len(pairs)} pairs have complete time and quality data."]
    if differences:
        lines += ["", "| Participant | Pair | Minutes saved | Extra USD | Comparable quality | Break-even USD/hour |",
                  "|---|---|---:|---:|---|---:|", *differences]
    else:
        lines += ["No paired developer-time conclusion is available."]
    return "\n".join(lines)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("records", type=Path)
    args = parser.parse_args()
    try:
        with args.records.open(newline="") as source:
            print(summarize(read_records(source)))
    except (OSError, ValueError, csv.Error) as error:
        parser.error(str(error))
