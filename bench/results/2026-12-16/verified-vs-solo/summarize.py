"""Export trial-level metrics without working directories, raw prompts or logs."""
import csv
import json
from pathlib import Path
import sys

REVIEW_ROLES = {"designer", "reviewer"}


def summarize(row):
    root = Path(row["root"])
    usage = row["usage"]
    assert row["known"] and len(usage) == row["calls"]
    assert all(u["model"] == "gpt-6-luna" and u["effort"] == "medium" and u["code"] == 0
               for u in usage)
    assert row["units"] == 10 * row["input"] - 9 * row["cached"] + 50 * row["output"]
    assert row["units"] == sum(u["units"] for u in usage)
    review = [u for u in usage if u["role"] in REVIEW_ROLES]
    assert all(not u["files"] for u in review)
    review_seconds = 0
    for meter in (root / "calls").glob("*/meter.json"):
        if json.loads(meter.read_text())["role"] in REVIEW_ROLES:
            review_seconds += meter.stat().st_mtime - meter.with_name("started").stat().st_mtime
    outcomes = []
    if row["arm"] != "solo":
        session, = (root / "home/goals").glob("goal-*")
        for attempt in ("run", "run-resume", "repair"):
            proof = session / attempt / "goal-checks.json"
            if proof.is_file():
                decision = json.loads(proof.read_text()).get("independent_review")
                if decision:
                    if "error" in decision:
                        outcomes.append("invalid")
                    elif all(t["matches"] for t in decision["traces"]):
                        outcomes.append("pass")
                    else:
                        outcomes.append("mismatch")
    assert row["passed"] == bool(row["scope"] and row["checks"] and all(row["checks"].values())
                                 and row["seconds"] <= 360 and row["units"] <= 2_500_000)
    exported = {k: row[k] for k in ("pair", "arm", "seconds", "units", "input", "cached",
                                     "output", "calls", "scope", "claimed", "passed", "base", "tip")}
    exported.update(roles=" ".join(row["roles"]), review=" ".join(outcomes),
                    review_units=sum(x["units"] for x in review),
                    review_seconds=round(review_seconds, 2),
                    accepted=bool(row["passed"] and row["claimed"]), **row["checks"])
    if "variant" in row:
        exported.update(variant=row["variant"], binary=row["binary"])
    return exported


def main(source, output=None):
    data = [summarize(x) for x in json.loads((Path(source) / "rows.json").read_text())]
    groups = {}
    for row in data:
        groups.setdefault(row.get("variant", row["arm"]), []).append(row)
        print(row["pair"], row.get("variant", row["arm"]), row["seconds"], row["units"],
              row["roles"], row["review"], row["passed"], row["accepted"])
    for label, rows in groups.items():
        cols = ("passed", "accepted", "calls", "seconds", "units", "review_seconds", "review_units")
        print(label, {k: round(sum(r[k] for r in rows), 2) for k in cols})
    if output:
        with Path(output).open("w", newline="") as f:
            writer = csv.DictWriter(f, fieldnames=data[0], lineterminator="\n")
            writer.writeheader()
            writer.writerows(data)


if __name__ == "__main__":
    main(*sys.argv[1:])
