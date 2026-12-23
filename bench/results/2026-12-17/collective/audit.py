"""Offline audit of the paired live results, including all pre-fix pilots."""
from collections import defaultdict
import json
from pathlib import Path
import re
import sys
import tempfile

HERE = Path(__file__).resolve().parent
NODES = {"B01": 1, "B02": 1, "B03": 2, "B05": 2, "B06": 4, "B18": 6}
ARMS = ("solo", "plain-2", "plain-4", "collective-2", "collective-4")
PROFILE = json.loads((HERE.parents[2] / "real-repo/boltons.json").read_text())
CASES = {k: [node.split("::")[-1] for node in PROFILE["tasks"][int(k[1:])-1]["cases"]]
         for k in NODES}


def archive(folder):
    """Copy only bounded scores and meters. Exclude prompts, logs and source."""
    rows = []
    for path in sorted(folder.glob("[123]-*/result.json")):
        row = json.loads(path.read_text())
        root = path.parent
        row["pilot"] = row["rep"] == 1 and row["arm"].startswith("collective")
        row["meters"] = [json.loads(m.read_text()) for m in sorted(root.glob("calls/*/meter.json"))]
        counts = {}
        misses = {}
        for key, n in NODES.items():
            lines = (root / f"final-private-{key}.log").read_text().splitlines()
            last = lines[-1]
            values = {k: int(v) for v, k in re.findall(r"(\d+) (passed|failed)", last)}
            assert sum(values.values()) == n, (path, key, last)
            counts[key] = values.get("passed", 0)
            misses[key] = [case for case in CASES[key] if any(
                line.startswith("FAILED ") and line.split()[1].endswith("::" + case)
                for line in lines)]
        row["nodes_passed"] = counts
        row["misses"] = misses
        if row["arm"] != "solo":
            (events,) = root.glob("home/goals/goal-*/run/events.jsonl")
            log = [json.loads(line) for line in events.read_text().splitlines()]
            row["starts_ms"] = {e["agent"]: e["t_ms"] for e in log
                                if e["event"] == "worker_phase" and e["phase"] == "checkout"}
            row["governor"] = [
                {key: e[key] for key in ("t_ms", "regime", "target_workers", "reason")}
                for e in log if e["event"] == "governor_update"
            ]
        rows.append(row)
    return rows


def audit(row):
    codes = row["codes"]
    assert row["arm"] in ARMS
    assert set(codes) == {"gate", *NODES, *("private-" + k for k in NODES)}
    assert set(codes.values()) <= {0, 1}
    for key, n in NODES.items():
        count = row["nodes_passed"][key]
        assert 0 <= count <= n and (count == n) == (codes["private-" + key] == 0)
        missed = row["misses"][key]
        assert len(set(missed)) == len(missed) == n - count and set(missed) <= set(CASES[key])
    assert len(row["meters"]) == row["calls"]
    assert row["roles"] == [m["role"] for m in row["meters"]]
    assert all(m["known"] and not m["returncode"] and m["model"] == "gpt-6-luna" and m["effort"] == "medium"
               for m in row["meters"])
    for field in ("input", "cached", "output", "units"):
        assert sum(m[field] for m in row["meters"]) == row[field]
    assert row["units"] == 10 * row["input"] - 9 * row["cached"] + 50 * row["output"]
    assert row["public"] == [k for k in NODES if codes[k] == 0]
    eligible = not codes["gate"] and row["seconds"] <= 360 and row["units"] <= 4_000_000
    assert row["solved"] == [k for k in row["public"] if eligible and not codes["private-" + k]]
    if row["arm"].startswith("collective"):
        (report,) = row["reports"]
        assert report["jobs"] == int(row["arm"][-1])
        assert row["roles"].count("scout") == 2 and report["assessments"] == 2
        assert row["roles"].count("editor") == len(report["dispatch"]) == len(NODES)
        assert sorted(report["confirmed"]) == sorted(row["public"])
        for finding in report["findings"]:
            assert finding["observed_fail"] == (finding["check"] in report["first_failed"])
            assert finding["disagreement"] == (len(set(finding["predict_fail"])) > 1)


def summarize(rows):
    groups = defaultdict(list)
    for row in rows:
        audit(row)
        name = row["arm"]
        print(row["rep"], name, "pilot" if row["pilot"] else "scored", row["seconds"],
              row["units"], len(row["public"]), sum(row["nodes_passed"].values()), row["solved"])
        if not row["pilot"]:
            groups[name].append(row)
    scored = [r for r in rows if not r["pilot"]]
    for key in NODES:
        common = set.intersection(*(set(r["misses"][key]) for r in scored))
        if common:
            print(key, "missed in every scored run", sorted(common))
    findings = [f for r in scored for report in r["reports"]
                for f in report["findings"]]
    disputes = [f for f in findings if f["disagreement"]]
    hits = [sum(f["predict_fail"][i] == f["observed_fail"] for f in findings) for i in (0, 1)]
    scouts = [m for r in rows if not r["pilot"] for m in r["meters"] if m["role"] == "scout"]
    print("First pass predictions", len(findings), "correct by assessor", hits,
          "always pass", sum(not f["observed_fail"] for f in findings),
          "disagreements", len(disputes), "failed among disagreements",
          sum(f["observed_fail"] for f in disputes), "scout units", sum(m["units"] for m in scouts))
    for arm in ARMS:
        group = groups[arm]
        assert sorted(r["rep"] for r in group) == ([2, 3] if arm.startswith("collective") else [1, 2])
        fixes = sum(len(r["solved"]) for r in group)
        elapsed = sum(r["seconds"] for r in group)
        units = sum(r["units"] for r in group)
        print(arm, "calls", sum(r["calls"] for r in group),
              "public", sum(len(r["public"]) for r in group),
              "nodes", sum(sum(r["nodes_passed"].values()) for r in group),
              "fixes", fixes, "mean seconds", round(elapsed / len(group), 2),
              "units", units, "units/fix", round(units / fixes) if fixes else None,
              "seconds/fix", round(elapsed / fixes, 2) if fixes else None)


if __name__ == "__main__":
    path = HERE / "results.json"
    if len(sys.argv) == 3 and sys.argv[1] == "--archive":
        data = archive(Path(sys.argv[2]))
        summarize(data)
        with tempfile.NamedTemporaryFile("w", dir=HERE, delete=False) as tmp:
            json.dump(data, tmp, indent=2)
            tmp.write("\n")
        Path(tmp.name).replace(path)
    elif len(sys.argv) == 1:
        summarize(json.loads(path.read_text()))
    else:
        sys.exit("usage: audit.py [--archive live-output-folder]")
