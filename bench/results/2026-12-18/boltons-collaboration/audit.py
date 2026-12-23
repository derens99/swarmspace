"""Recompute win counts, costs and wall-time partitions from the frozen records."""
import json
from collections import Counter
from math import isclose
from pathlib import Path
from statistics import median

CASES = {"B01": 1, "B02": 1, "B03": 2, "B05": 2, "B06": 4, "B18": 6}
MODES = ("off", "adaptive")
PRIORITY = (
    "Queue verification", "Acceptance", "Worker tests", "Editing", "Coordination",
    "Other worker tools", "Model session", "Queue / unclassified",
)


def check_clock(row, trace):
    """Replay relative observation times, counting each wall interval once."""
    assert trace["trial"] == row["label"]
    active = {}
    wall = Counter()
    previous = runner = repair = 0
    for t, actor, phase in trace["events"] + [[row["wall"], "swarm", "done"]]:
        assert previous <= t <= row["wall"]
        dt = t - previous
        winner = next((p for p in PRIORITY if p in active.values()), "Setup")
        wall[winner] += dt
        runner += dt * sum(a.startswith("agent-") for a in active)
        repair += dt * sum(a.endswith(" repair") for a in active)
        previous = t
        if phase == "done":
            del active[actor]
        else:
            assert phase in PRIORITY
            active[actor] = phase
    assert not active
    # The observer sampled elapsed time and the last interval separately.
    for label in wall.keys() | row["timing"].keys():
        assert isclose(wall[label], row["timing"].get(label, 0), abs_tol=0.005)
    assert isclose(runner, row["agent_s"], abs_tol=0.005)
    assert isclose(repair, row["repair_session_s"], abs_tol=0.005)


def verify(data):
    plan = data["plan"]
    rows = data["trials"]
    expected = [
        [int(issue[1:]), mode, rep]
        for rep in (1, 2, 3)
        for i, issue in enumerate(CASES)
        for mode in (MODES if (i + rep) % 2 else MODES[::-1])
    ]
    assert plan["plan"] == expected and len(rows) == 36
    traces = Path(__file__).with_name("activity.jsonl").read_text().splitlines()
    assert len(traces) == len(rows)
    for r, key, line in zip(rows, expected, traces):
        check_clock(r, json.loads(line))
        assert [int(r["issue"][1:]), r["mode"], r["rep"]] == key
        assert r["known"] and r["fresh"] == r["input"] - r["cached"] >= 0
        assert r["units"] == 10 * r["fresh"] + r["cached"] + 50 * r["output"]
        assert isclose(r["usd"], r["units"] / 1e8)
        assert r["calls"] == len(r["roles"]) > 0
        assert min(r["timing"].values()) >= 0
        assert isclose(sum(r["timing"].values()), r["wall"], abs_tol=0.005)
        assert r["private_passed"] + r["private_failed"] == CASES[r["issue"]]
        assert r["scope"] == (r["changed"] == plan["controls"][r["issue"]]["paths"])
        assert r["scope"] or (not r["changed"] and r["tip"] == plan["base"])
        assert r["calls"] == len(r["runner_exit"])
        if r["mode"] == "adaptive":
            assert r["event_count"] == sum(r["events"].values())
        assert r["solved"] == (
            r["status"] == 0 and r["scope"] and r["public_ok"]
            and r["regressions"] == r["private_failed"] == 0
            and r["units"] <= plan["units"] and r["wall"] <= plan["seconds"]
        )
    return rows


def summarize(rows):
    for mode in MODES:
        group = [r for r in rows if r["mode"] == mode]
        totals = {key: sum(r[key] for r in group) for key in (
            "solved", "public_ok", "regressions", "private_passed", "wall", "agent_s",
            "grading_s", "repair_session_s", "calls", "fresh", "cached", "output",
            "units", "worker_edits", "helpers", "notes", "spawned", "extra", "gate_runs",
            "accept_failures", "worker_test_commands", "requeued", "repaired", "flake_reruns",
        )}
        print(mode, totals)
        print("median seconds", median(r["wall"] for r in group))
        print("USD per fix", totals["units"] / 1e8 / totals["solved"] if totals["solved"] else None)
        print("seconds by activity", sum((Counter(r["timing"]) for r in group), Counter()))
        print("collaboration events", sum((Counter(r["events"]) for r in group), Counter()))
    pairs = Counter()
    for issue in CASES:
        by_mode = [
            [r["solved"] for r in rows if r["issue"] == issue and r["mode"] == m]
            for m in MODES
        ]
        pairs.update(zip(*by_mode))
        print(issue, *by_mode)
    print("paired outcomes (off, adaptive)", pairs)


if __name__ == "__main__":
    summarize(verify(json.loads(Path(__file__).with_name("results.json").read_text())))
