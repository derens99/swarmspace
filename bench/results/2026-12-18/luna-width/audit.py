"""Audit frozen Luna scaling records. Only --grade runs submitted code."""
from collections import Counter
import json
from pathlib import Path
import re
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "protocols"))
import luna_width as lab

KEYS = [lab.project.key(i) for i in lab.IDS]


def counts(path, code):
    lines = path.read_text().splitlines()
    if not lines or code not in (0, 1):
        raise ValueError(f"unexpected pytest status {code} in {path}")
    groups = {k: int(n) for n, k in re.findall(r"(\d+) (passed|failed|skipped|errors?)\b", lines[-1])}
    failures = groups.get("failed", 0)
    passed = groups.get("passed", 0)
    if not passed + failures or code != int(failures > 0) or sum(groups.values()) != passed + failures:
        raise ValueError(f"unexpected pytest summary in {path}: {lines[-1]}")
    return passed, failures


def overlap(calls):
    points = []
    for call in calls:
        if call["interval"] is not None:
            left, right = call["interval"]
            if not 0 <= left < right:
                raise ValueError("invalid session interval")
            points.extend([(left, 1), (right, -1)])
    current = last = 0
    durations = Counter()
    for t, change in sorted(points):
        if t > last and current:
            durations[current] += t - last
        current += change
        last = t
    peak = max(durations, default=0)
    return peak, round(durations[peak], 4), round(sum(k*v for k, v in durations.items()), 4)


def solved(row):
    if row["regressions"] or row["queue"]["interrupted"] or row["seconds"] > lab.TRIAL_LIMIT:
        return set()
    return {k for k in KEYS if row["grade"][k]["public"] and not row["grade"][k]["failed"]}


def usage(row):
    meters = [c["meter"] for c in row["calls"]]
    if not all(meters):
        return None
    combined = lab.run.combine_usage(meters)
    return combined["units"] if combined["known"] else None


def task_outcomes(root, n):
    records = {}
    for line in (root / "queue/results.tsv").read_text().splitlines():
        if line.startswith("agent-"):
            name, outcome, *_ = line.split("\t")
            if name in records or not re.fullmatch("[a-z_]+", outcome):
                raise ValueError(f"invalid worker result for {name} in {root}")
            records[name] = outcome
    assert len(records) == n
    return [records[f"agent-{i}"] for i in range(1, n + 1)]


def task_hashes(root, n):
    return [lab.run.digest(root / f"part-{i}.md") for i in range(1, n + 1)]


def validate_plan(plan, rows):
    if [(r["rep"], r["width"]) for r in rows] != lab.PLAN:
        raise ValueError("expected every submission in frozen order")
    assert plan["order"] == [list(pair) for pair in lab.PLAN]
    assert plan["model"] == lab.MODEL and plan["base"] == lab.BASE
    assert plan["effort"] == "medium" and plan["trial_limit"] == lab.TRIAL_LIMIT
    assert plan["worker_limit"] == lab.WORKER_LIMIT
    assert plan["groups"] == {str(n): g for n, g in lab.GROUPS.items()}
    for n, groups in lab.GROUPS.items():
        assert len(groups) == n and all(groups)
        assert sorted(i for part in groups for i in part) == list(lab.IDS)
    for control, code in (("base", 1), ("reference", 0)):
        expected = {k: code for key in KEYS for k in (key, "private-" + key)}
        assert plan["controls"][control] == {"gate": 0, **expected}


def grade(folder, extend=False):
    plan = lab.read(folder / "plan.json")
    rows = lab.read(folder / "frozen.json")
    validate_plan(plan, rows)
    if (folder / "solo-plan.json").exists():
        extra = lab.read(folder / "solo.json")
        assert lab.read(folder / "solo-plan.json") == [list(p) for p in lab.SOLO_CHECK]
        if [(row["rep"], row["width"]) for row in extra] != lab.SOLO_CHECK:
            raise ValueError("supplemental solo submissions are incomplete")
        rows += extra
    previous = []
    if extend:
        prior = lab.read(folder / "results.json")
        assert prior["plan"] == plan
        previous = prior["trials"]
        added = {"grade", "grade_s", "regressions", "outcomes", "task_sha256"}
        assert [{k: v for k, v in r.items() if k not in added}
                for r in previous] == rows
        rows = []
    if (folder / "serial-plan.json").exists():
        assert lab.read(folder / "serial-plan.json") == dict(order=[list(p) for p in lab.SERIAL_CHECK], jobs=1)
        serial = lab.read(folder / "serial.json")
        assert [(r["rep"], r["width"]) for r in serial] == lab.SERIAL_CHECK
        assert all(r["jobs"] == 1 for r in serial)
        rows += serial
    elif extend:
        raise ValueError("missing serial control")
    assert lab.run.digest(folder / "swarm") == plan["binary"]
    assert all(lab.run.digest(folder / k) == v for k, v in plan["grader"].items())
    scripts = lab.checks(folder)
    sizes = {}
    for key in ["gate", *("private-" + k for k in KEYS)]:
        total, errors = counts(folder / f"reference-{key}.log", 0)
        assert not errors
        sizes[key] = total
    if extend:
        assert sizes == prior["sizes"]
    for row in rows:
        root = folder / f'r{row["rep"]}-n{row["width"]}'
        assert row == lab.read(root / "frozen.json")
        repo, tip = root / "repo", row["tip"]
        summary = lab.read(root / "queue/summary.json")
        assert tip == summary["verified_tip"] == lab.run.git(repo, "rev-parse", "review").decode().strip()
        assert re.fullmatch("[a-f0-9]{40}", tip)
        changed = lab.run.git(repo, "diff", "--no-renames", "--name-only", "-z", lab.BASE, tip)
        assert set(changed.decode().split("\0")[:-1]) == set(row["blobs"]) <= set(lab.paths(lab.IDS))
        start = time.monotonic()
        with tempfile.TemporaryDirectory(dir=root) as tmp:
            tree = Path(tmp) / "tree"
            lab.project.unpack(repo, lab.BASE, tree, "boltons")
            for name, blob in row["blobs"].items():
                entry = lab.run.git(repo, "ls-tree", tip, "--", name)
                assert entry == f"100644 blob {blob}\t{name}\n".encode()
                assert int(lab.run.git(repo, "cat-file", "-s", blob)) <= 1024 * 1024
                (tree / name).write_bytes(lab.run.git(repo, "cat-file", "blob", blob))
            def snapshot():
                return {p: lab.run.digest(tree / p) for p in lab.paths(lab.IDS)}
            before = snapshot()
            codes = {key: lab.project.probe(root, tree, scripts, key, "score") for key in scripts}
            assert before == snapshot()
        passed, row["regressions"] = counts(root / "score-gate.log", codes["gate"])
        assert passed + row["regressions"] == sizes["gate"]
        row["grade"] = {}
        for key in KEYS:
            private = "private-" + key
            passed, failed = counts(root / f"score-{private}.log", codes[private])
            assert passed + failed == sizes[private] and codes[key] in (0, 1)
            row["grade"][key] = dict(public=codes[key] == 0, passed=passed, failed=failed)
        row["grade_s"] = round(time.monotonic() - start, 3)
        lab.save(root / "score.json", row)
        print(root.name, "solved", len(solved(row)), "regressions", row["regressions"], flush=True)
    for row in previous + rows:
        root = folder / f'r{row["rep"]}-n{row["width"]}'
        row["outcomes"] = task_outcomes(root, row["width"])
        row["task_sha256"] = task_hashes(root, row["width"])
    return dict(plan=plan, sizes=sizes, trials=previous + rows)


def summary(rows):
    n = len(rows)
    fixes = sum(len(solved(r)) for r in rows)
    total_s = sum(r["seconds"] for r in rows)
    meters = [usage(r) for r in rows]
    cost = sum(meters) / 1e8 if None not in meters else None
    return dict(solves=fixes, attempts=n*len(KEYS), mean_s=round(total_s/n, 3),
                seconds_per_fix=round(total_s/fixes, 3) if fixes else None,
                fixes_per_minute=round(60*fixes/total_s, 3),
                mean_usd=round(cost/n, 9) if cost is not None else None,
                usd_per_fix=round(cost/fixes, 9) if cost is not None and fixes else None,
                consistent=sorted(set.intersection(*(solved(r) for r in rows))),
                missed=sorted(set(KEYS) - set.union(*(solved(r) for r in rows))))


def audit(data):
    rows = data["trials"]
    validate_plan(data["plan"], rows[:len(lab.PLAN)])
    supplements = rows[len(lab.PLAN):]
    extra = [r for r in supplements if r["width"] == 1]
    serial = [r for r in supplements if r["width"] == 3]
    assert supplements == extra + serial
    assert all("jobs" not in r for r in rows[:len(lab.PLAN)] + extra)
    if extra:
        assert [(r["rep"], r["width"]) for r in extra] == lab.SOLO_CHECK
    if serial:
        assert [(r["rep"], r["width"]) for r in serial] == lab.SERIAL_CHECK
        assert all(r["jobs"] == 1 for r in serial)
    assert data["sizes"]["gate"] == 340
    assert sum(data["sizes"]["private-" + k] for k in KEYS) == 45
    expected_tasks = {}
    with tempfile.TemporaryDirectory() as tmp:
        for n in lab.GROUPS:
            lab.write_tasks(Path(tmp), n, dict.fromkeys(KEYS, "true"))
            expected_tasks[n] = task_hashes(Path(tmp), n)
    for row in rows:
        n = row["width"]
        assert row["task_sha256"] == expected_tasks[n]
        assert 0 < row["seconds"] and row["queue"]["wall_s"] <= row["seconds"]
        assert re.fullmatch("[0-9a-f]{40}", row["tip"])
        assert set(row["blobs"]) <= set(lab.paths(lab.IDS))
        assert all(re.fullmatch("[0-9a-f]{40}", b) for b in row["blobs"].values())
        assert sorted(row["grade"]) == KEYS
        assert len(row["outcomes"]) == n
        assert row["outcomes"].count("accepted") == row["queue"]["landed"]
        assert row["outcomes"].count("tests_failed") <= row["queue"]["rejected"]
        assert 0 <= row["regressions"] <= data["sizes"]["gate"]
        for key, outcome in row["grade"].items():
            assert type(outcome["public"]) is bool
            assert min(outcome["failed"], outcome["passed"]) >= 0
            assert outcome["passed"] + outcome["failed"] == data["sizes"]["private-" + key]
        if not row["blobs"]:
            assert not solved(row)
        assert [c["worker"] for c in row["calls"]] == list(range(1, n + 1))
        for c in row["calls"]:
            m = c["meter"]
            if m is not None:
                assert m["model"] == lab.MODEL and m["effort"] == "medium" and m["cache_write"] == 0
                assert c["interval"] and c["interval"][1] <= row["seconds"]
                assert abs(c["interval"][1] - c["interval"][0] - m["seconds"]) < 1
                if m["known"]:
                    assert lab.run.combine_usage([m])["known"]
        peak, at_peak, work = overlap(row["calls"])
        assert peak <= row.get("jobs", n)
        print(row["rep"], n, "jobs", row.get("jobs", n), "overlap", peak, at_peak, "avg", round(work/row["seconds"], 2),
              "seconds", row["seconds"], "units", usage(row), "fixes", len(solved(row)),
              "missed", sorted(set(KEYS) - solved(row)))
    for n in sorted(lab.GROUPS):
        group = [r for r in rows if r["width"] == n and r["rep"] <= 2]
        print(n, json.dumps(summary(group)))
    if extra:
        print("additional solo", json.dumps(summary(extra)))
        print("all solo", json.dumps(summary([r for r in rows if r["width"] == 1])))
    if serial:
        print("three sessions in series", json.dumps(summary(serial)))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("audit requires assertions, run without -O")
    if len(sys.argv) == 1:
        audit(lab.read(HERE / "results.json"))
    elif len(sys.argv) == 3 and sys.argv[1] in ("--grade", "--grade-serial"):
        folder = Path(sys.argv[2]).resolve()
        data = grade(folder, extend=sys.argv[1] == "--grade-serial")
        audit(data)
        lab.save(folder / "results.json", data)
    else:
        sys.exit("usage: audit.py [--grade RUN_DIRECTORY | --grade-serial RUN_DIRECTORY]")
