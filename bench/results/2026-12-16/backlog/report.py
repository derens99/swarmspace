"""Audit an archived comparison without calling Codex or executing patches."""
from collections import Counter
from pathlib import Path
import json
import sys


def load(folder, allow_partial=False):
    def read(name):
        return json.loads((folder / (name + ".json")).read_text())

    plan, rows, controls = read("plan"), read("results"), read("controls")
    order = [[r["group"], r["rep"], r["arm"]] for r in rows]
    assert order == plan["order"][:len(rows)]
    assert allow_partial or len(rows) == len(plan["order"])
    for row in rows:
        group = row["group"]
        ids = [k for k in controls[group] if k.startswith(("B", "F"))]
        assert controls[group]["gate"] == [0, 0]
        assert row["total"] == len(ids)
        assert row["codes"].keys() == controls[group].keys()
        for k in ids:
            assert controls[group][k] == controls[group]["private-"+k] == [1, 0]
        assert 0 <= row["cached"] <= row["input"]
        assert row["units"] == 10*row["input"] - 9*row["cached"] + 50*row["output"]
        expected = {file for k in ids for file in controls[k]["paths"]}
        assignments = [set(s) for s in row["scopes"]]
        assert len(assignments) == row["calls"] == (1 if row["arm"] == "solo" else plan["jobs"])
        assert set.union(*assignments) == expected
        assert sum(map(len, assignments)) == len(expected)
        assert all(any(set(controls[k]["paths"]) <= owned for owned in assignments) for k in ids)
        assert row["scope"] and set(row["changed"]) <= expected
        codes = row["codes"]
        assert set(codes.values()) <= {0, 1}
        eligible = (not codes["gate"] and row["seconds"] <= plan["limit_s"]
                    and row["units"] <= plan["limit_units"])
        assert sorted(row["solved"]) == sorted(
            k for k in ids if eligible and not codes[k] and not codes["private-"+k])
    return rows


def summary(rows):
    out = {}
    for arm in ("solo", "team"):
        trials = [r for r in rows if r["arm"] == arm]
        solved = sum(len(r["solved"]) for r in trials)
        total = sum(r["total"] for r in trials)
        seconds = sum(r["seconds"] for r in trials)
        complete = sum(len(r["solved"]) == r["total"] for r in trials)
        claims = sum(r["reported"] for r in trials)
        false = sum(r["reported"] and len(r["solved"]) < r["total"] for r in trials)
        private_misses = Counter(k[8:] for r in trials for k, code in r["codes"].items()
                                 if code and k.startswith("private-"))
        out[arm] = dict(solved=solved, total=total, complete=complete, trials=len(trials),
                        claims=claims, false_claims=false, seconds=round(seconds, 2),
                        units=sum(r["units"] for r in trials), calls=sum(r["calls"] for r in trials),
                        private_misses=dict(private_misses))
    return out


if __name__ == "__main__":
    data = load(Path(sys.argv[1]) if len(sys.argv)>1 else Path(__file__).resolve().parent)
    for name, subset in [
        ("All batches", data),
        ("First round", [r for r in data if r["rep"] == 1]),
        ("Reversed", [r for r in data if r["rep"] == 2]),
        ("New issues", [r for r in data if r["group"] != "A"]),
    ]:
        print(name, summary(subset))
