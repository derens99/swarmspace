"""Verify scoring and summarize matched runs from archived records only."""
from hashlib import sha256
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
BACKLOG = HERE.parent / "backlog"
sys.path.insert(0, str(BACKLOG))
import report


def validate(folder):
    plan = json.loads((folder/"plan.json").read_text())
    sources = {"backlog-plan":BACKLOG/"plan.json", "faker-plan":BACKLOG/"faker/plan.json",
               "report.py":BACKLOG/"report.py", "plan.json":HERE/"plan.json",
               "suite_replay.py":HERE/"suite_replay.py", "compare.py":HERE/"compare.py"}
    for key, expected in plan["hashes"].items():
        if key in {"swarm", "run.py", "gate-sandbox.sh"}:
            continue
        assert sha256(sources.get(key,folder/key).read_bytes()).hexdigest() == expected, key
    if folder == HERE:
        did_resume = json.loads((folder/"initial-plan.json").read_text())
        did_resume["hashes"]["compare.py"] = plan["hashes"]["compare.py"]
        assert did_resume == plan
        assert json.loads((folder/"replay.json").read_text())["binary"] == plan["hashes"]["swarm"]
        expected = {}
        for p in (BACKLOG,BACKLOG/"faker"):
            expected.update(json.loads((p/"controls.json").read_text()))
        assert expected == json.loads((folder/"controls.json").read_text())
    return report.load(folder)


def summarize(rows):
    grouped = {}
    for r in rows:
        grouped.setdefault((r["group"], r["rep"]), {})[r["arm"]] = r
    paired = [(v["solo"],v["team"]) for v in grouped.values()]
    stats = {}
    for key, subset in [
        ("all",paired),
        ("both_changed",[(s,t) for s,t in paired if s["changed"] and t["changed"]]),
        ("boltons",[(s,t) for s,t in paired if s["group"] != "F"]),
        ("faker",[(s,t) for s,t in paired if s["group"] == "F"]),
        ("first",[(s,t) for s,t in paired if s["rep"] == 1]),
        ("reverse",[(s,t) for s,t in paired if s["rep"] == 2]),
    ]:
        if not subset:
            continue
        data = [r for pair in subset for r in pair]
        subset_stats = report.summary(data)
        for arm in ("solo","team"):
            stats_arm = subset_stats[arm]
            del stats_arm["private_misses"]
            runs = [r for r in data if r["arm"] == arm]
            stats_arm["empty"] = sum(not r["changed"] for r in runs)
            stats_arm["public"] = sum(sum(len(k)==3 and not c for k,c in r["codes"].items()) for r in runs)
            if stats_arm["solved"]:
                stats_arm["seconds_per_fix"] = round(stats_arm["seconds"]/stats_arm["solved"],2)
        subset_stats["team_faster"] = sum(t["seconds"]<s["seconds"] for s,t in subset)
        subset_stats["team_more"] = sum(len(t["solved"])>len(s["solved"]) for s,t in subset)
        subset_stats["team_both"] = sum(t["seconds"]<s["seconds"] and len(t["solved"])>len(s["solved"])
                                        for s,t in subset)
        stats[key] = subset_stats
    return stats


if __name__ == "__main__":
    for base in [HERE,HERE/"scale"]:
        print(base.name, json.dumps(summarize(validate(base)),indent=2))
