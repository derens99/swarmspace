"""Report all paired rows, keeping incomplete results and failures visible."""
import csv
from pathlib import Path
import statistics
import sys


def read(paths):
    pairs = {}
    for path in paths:
        with Path(path).open() as handle:
            rows = list(csv.DictReader(handle))
        for row in rows:
            key = row["pair"], row["rep"]
            pair = pairs.setdefault(key, {})
            assert row["arm"] in ("one", "solo") and row["arm"] not in pair
            pair[row["arm"]] = row
            assert int(row["units"]) == 10*int(row["input"]) - 9*int(row["cached"]) + 50*int(row["output"])
            passed = (all(row[k]=="True" for k in ("scope", "gate", "example", "hidden"))
                      and float(row["seconds"]) <= 360 and int(row["units"]) <= 2_500_000)
            assert passed == (row["passed"] == "True")
            assert (row["accepted"]=="True") == (passed and row["claimed"]=="True")
    for key, pair in pairs.items():
        assert set(pair) == {"one", "solo"}, key
        assert pair["one"]["base"] == pair["solo"]["base"], key
    return pairs


def summarize(pairs):
    results = {}
    for arm in ("solo", "one"):
        rows = [p[arm] for p in pairs.values()]
        if not rows:
            continue
        times = [float(r["seconds"]) for r in rows]
        accepted = sum(r["accepted"]=="True" for r in rows)
        results[arm] = dict(
            tasks=len(rows), accepted=accepted,
            false_claims=sum(r["claimed"]=="True" and r["passed"]=="False" for r in rows),
            seconds=round(sum(times), 2),
            seconds_per_success=round(sum(times)/accepted, 2) if accepted else None,
            median=round(statistics.median(times), 2),
            units=sum(int(r["units"]) for r in rows),
            calls=sum(int(r["calls"]) for r in rows),
            faster=sum(float(p[arm]["seconds"]) < float(p["solo" if arm=="one" else "one"]["seconds"])
                       for p in pairs.values()))
    return results


def main(*paths):
    pairs = read(paths)
    for (task, rep), pair in pairs.items():
        def describe(arm):
            r=pair[arm]
            return f"{r['seconds']}s " + ("pass" if r["accepted"]=="True" else "FAIL")
        print(task, rep, describe("solo"), describe("one"))
    for title, select in [
        ("all", lambda k: True),
        ("original", lambda k: k[0] in "WR"),
        ("without R1", lambda k: k!="R1"),
        ("hard", lambda k: k[0]=="H"),
        ("Boltons", lambda k: k[0]=="B"),
    ]:
        result = summarize({k: v for k,v in pairs.items() if select(k[0])})
        if result:
            print(title, result)


if __name__ == "__main__":
    main(*sys.argv[1:])
