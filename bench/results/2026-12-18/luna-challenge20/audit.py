"""Grade frozen submissions or recompute the paired comparison offline."""
import json
import math
import os
from pathlib import Path
import re
import statistics
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "protocols"))
import luna_challenge20 as lab

ARMS = ("ordinary", "challenge")
ROLES = {"ordinary": ["solo", "review1", "review2", "review3"],
         "challenge": ["A", "B", "synthesis"]}


def counts(log, code):
    last = log.read_text().splitlines()[-1]
    summary = {k: int(n) for n, k in re.findall(r"(\d+) (passed|failed|skipped|errors?)\b", last)}
    passed, failed = summary.get("passed", 0), summary.get("failed", 0)
    if not (passed + failed == sum(summary.values()) > 0 and code == int(failed > 0)):
        raise ValueError(f"Unexpected pytest status {code} in {log}: {last}")
    return [passed, failed]


def score(root, tree, scripts, key, label):
    def check(name):
        return lab.project.probe(root, tree, scripts, name, label)

    gate = counts(root / f"{label}-gate.log", check("gate"))
    public = check(key)
    if public not in (0, 1):
        raise ValueError(f"Unexpected public status {public} for {label}")
    held = counts(root / f"{label}-private-{key}.log", check("private-" + key))
    result = dict(existing=gate, public=not public, withheld=held)
    if "generated" in scripts:
        if check("generated"):
            raise ValueError(f"Cannot replay generated cases for {label}")
        lines = (root / f"{label}-generated.log").read_text().splitlines()
        observations = [json.loads(line) for line in lines]
        cases = json.loads(scripts["generated"].splitlines()[-2])
        assert [r[0] for r in observations] == cases and all(r[1] == "ok" for r in observations)
        passed = sum(r[1] == r[2] for r in observations)
        result["generated"] = [passed, len(cases)-passed]
    return result


def observations(folder, row, scripts):
    if "summary" not in row:
        return
    i = row["issue"]
    out = folder / (lab.project.key(i) + "-challenge") / "out"
    evidence = lab.read(out/"evidence.json")
    summary = row["summary"]
    inputs = [r["case"] for r in evidence]
    assert len(inputs) == len({tuple(v) for v in inputs}) == summary["cases"]
    assert all(r["expected"] == "ok" and len(r["observations"]) == 3 for r in evidence)
    different = [r for r in evidence if r["observations"][0] != r["observations"][1]]
    best = ROLES["challenge"].index(summary["selected"])
    assert summary["disagreements"] == len(different)
    assert summary["resolved"] == sum(r["observations"][best] == "ok" for r in different)
    row["evidence_sha256"] = lab.run.digest(out/"evidence.json")
    row["patterns"] = {}
    for item in evidence:
        pattern = "".join("P" if value == "ok" else "F" for value in item["observations"])
        row["patterns"][pattern] = row["patterns"].get(pattern, 0) + 1
    scripts["generated"] = lab.generated_script(folder, i, inputs)


def grade(folder, controls):
    """Only this path executes candidate code. Never expose private cases to sessions."""
    os.environ["UV_CACHE_DIR"] = str(folder / "cache")
    plan = lab.read(folder/"plan.json")
    assert plan == json.loads(json.dumps(lab.plan(folder, controls)))
    rows = lab.read(folder/"frozen.json")
    assert [[r["issue"], r["arm"]] for r in rows] == plan["order"]
    by_key = {(r["issue"], r["arm"]): r for r in rows}
    for row in rows:
        trial = folder / (lab.project.key(row["issue"]) + "-" + row["arm"])
        if "summary" in row:
            assert row == lab.read(trial/"frozen.json")
            assert row["summary"] == lab.read(trial/"out/summary.json")
        else:
            assert row == lab.read(trial/"interrupted.json")
        assert row["usage"] == lab.run.trial_usage(trial)
    root = folder / "grades"
    root.mkdir(exist_ok=True)
    scripts = lab.project.checks(controls, folder/"env/bin/python", lab.IDS)
    checks = {}
    for i in lab.IDS:
        key, paths = lab.project.key(i), lab.PATHS[i]
        repo = folder / f"{key}-ordinary" / "repo"
        scripts.pop("generated", None)
        observations(folder, by_key[i, "challenge"], scripts)
        checks[key] = {}
        for name in ("base", "reference"):
            with tempfile.TemporaryDirectory(dir=root) as tmp:
                tree = Path(tmp) / "tree"
                lab.project.unpack(repo, lab.BASE, tree, "boltons")
                if name == "reference":
                    for path in paths:
                        (tree/path).write_bytes((controls/name/path).read_bytes())
                g = checks[key][name] = score(root, tree, scripts, key, f"{key}-{name}")
                assert g["existing"] == [340, 0] and g["public"] == (name == "reference")
                assert bool(g["withheld"][1]) == (name == "base")
        cache = {}
        for arm in ARMS:
            row = by_key[i, arm]
            if "summary" not in row:
                continue
            out = folder / f"{key}-{arm}" / "out"
            data = row["summary"]
            assert data["base"] == lab.BASE and as_list(data["path"]) == paths
            row["grades"] = {}
            for candidate in data["candidates"]:
                role = candidate["role"]
                assert role in ROLES[arm]
                patch = out / (role + ".patch")
                if role == data["selected"]:
                    assert patch.read_bytes() == (out/"selected.patch").read_bytes()
                with tempfile.TemporaryDirectory(dir=root) as tmp:
                    tree = Path(tmp) / "tree"
                    lab.project.unpack(repo, lab.BASE, tree, "boltons")
                    if patch.stat().st_size:
                        lab.run.git(tree, "apply", "--whitespace=nowarn", str(patch))
                    hashes = tuple(as_list(candidate["sha256"]))
                    assert tuple(lab.run.digest(tree/p) for p in paths) == hashes
                    if hashes not in cache:
                        cache[hashes] = score(root, tree, scripts, key, f"{key}-{arm}-{role}")
                        assert tuple(lab.run.digest(tree/p) for p in paths) == hashes
                    row["grades"][role] = cache[hashes]
            print(key, arm, data["selected"], row["grades"][data["selected"]], flush=True)
            # Keep the archive free of raw logs, absolute paths and generated source.
            for c in data["candidates"]:
                c.pop("gate_detail")
                c.pop("properties")
            lab.save(root / f"{key}-{arm}.json", row)
    return dict(plan=plan, controls=checks, rows=rows)


def as_list(value):
    return value if isinstance(value, list) else [value]


def selected(row, role=None):
    if "summary" not in row:
        return {}
    return row["grades"][role or row["summary"]["selected"]]


def solved(row, role=None):
    g = selected(row, role)
    return bool(g and row["budget"] and g["public"] and not g["existing"][1] and not g["withheld"][1])


def check_selection(row):
    """Recompute the winner from the replayed grades and case intersections."""
    summary = row["summary"]
    candidates = summary["candidates"]
    if row["arm"] == "ordinary":
        passing = [c["role"] for c in candidates if c["gate"]]
        assert summary["selected"] == (passing or ["review3"])[-1]
        return
    patterns = row["patterns"]
    assert all(re.fullmatch("[PF]{3}", k) and n > 0 for k, n in patterns.items())
    assert sum(patterns.values()) == summary["cases"] > 0
    assert summary["recalled"] == 0
    different = sum(n for k, n in patterns.items() if k[0] != k[1])
    both_fail = sum(n for k, n in patterns.items() if k.startswith("FF"))
    assert different <= summary["disagreements"] <= different + both_fail
    assert 0 <= summary["resolved"] <= summary["disagreements"]
    a, b, synthesis = candidates

    def rank(candidate):
        return (not candidate["gate"], candidate["failed"])

    best = int(rank(b) < rank(a))
    regressions = sum(n for k, n in patterns.items() if k[best] == "P" and k[2] == "F")
    assert len(summary["synthesis_regressions"]) == regressions
    if not regressions and rank(synthesis) < rank(candidates[best]):
        best = 2
    assert summary["selected"] == candidates[best]["role"]


def audit(data):
    plan, rows = data["plan"], data["rows"]
    assert plan["order"] == [list(pair) for pair in lab.ORDER]
    assert plan["order"] == [[r["issue"], r["arm"]] for r in rows]
    assert plan["base"] == lab.BASE and plan["limits"] == [360, 4_000_000]
    assert plan["model"] == lab.MODEL and plan["effort"] == "medium" and plan["calls"] == 4
    assert plan["harness"][lab.PROBE.name] == lab.run.digest(lab.PROBE)
    assert plan["harness"][lab.pilot.PROBE.name] == lab.run.digest(lab.pilot.PROBE)
    assert set(data["controls"]) == {lab.project.key(i) for i in lab.IDS}
    assert sum(sum(c["reference"]["withheld"]) for c in data["controls"].values()) == 45
    for control in data["controls"].values():
        base, reference = control["base"], control["reference"]
        assert base["existing"] == reference["existing"] == [340, 0]
        assert not base["public"] and reference["public"]
        assert base["withheld"][1] > 0 and not reference["withheld"][1]
        assert sum(base["withheld"]) == sum(reference["withheld"])
    replayed = {}
    for row in rows:
        usage = row["usage"]
        if "summary" not in row:
            assert row["status"] != 0
            continue
        summary, arm = row["summary"], row["arm"]
        roles = ROLES[arm]
        assert summary["base"] == plan["base"]
        assert as_list(summary["path"]) == plan["paths"][str(row["issue"])]
        assert usage["calls"] == len(usage["usage"]) == 4
        assert sorted(usage["roles"]) == sorted(roles + (["properties"] if arm == "challenge" else []))
        assert sorted(usage["roles"]) == sorted(c["role"] for c in usage["usage"])
        assert all(c["model"] == plan["model"] and c["effort"] == plan["effort"] for c in usage["usage"])
        total = lab.run.combine_usage(usage["usage"])
        assert total["known"] and all(usage[k] == v for k, v in total.items())
        assert row["budget"] == (row["seconds"] <= plan["limits"][0] and total["units"] <= plan["limits"][1])
        assert [c["role"] for c in summary["candidates"]] == roles and summary["selected"] in roles
        ref = data["controls"][lab.project.key(row["issue"])]["reference"]
        for j, c in enumerate(summary["candidates"]):
            g = row["grades"][c["role"]]
            hashes = tuple(as_list(c["sha256"]))
            assert len(hashes) == len(as_list(summary["path"]))
            assert all(re.fullmatch("[0-9a-f]{64}", h) for h in hashes)
            assert replayed.setdefault((row["issue"], hashes), g) == g
            for name in ("existing", "withheld", "generated"):
                if name in ref:
                    assert len(g[name]) == 2 and all(type(n) is int and n >= 0 for n in g[name])
                    assert sum(g[name]) == sum(ref[name])
            assert c["gate"] == (g["public"] and not g["existing"][1]), (row["issue"], arm, c, g)
            if arm == "challenge":
                assert g["generated"] == [c["passed"], c["failed"]]
                assert sum(n for k, n in row["patterns"].items() if k[j] == "F") == c["failed"]
        check_selection(row)
        g = selected(row)
        assert summary["accepted"] == bool(g["public"] and not g["existing"][1] and
                                           (arm == "ordinary" or not g["generated"][1]))
    print("Distinct candidate versions across issues", len(replayed))
    for title, ids in (("All", lab.IDS), ("New", sorted(set(lab.IDS)-set(lab.pilot.DOMAINS))),
                       ("Pilot", sorted(lab.pilot.DOMAINS))):
        report(title, [r for r in rows if r["issue"] in ids])
    for arm in ARMS:
        completed = [r for r in rows if r["arm"] == arm and "summary" in r]
        accepted = [r for r in completed if r["summary"]["accepted"]]
        print(arm, "accepted", len(accepted), "accepted and solved", sum(map(solved, accepted)),
              "solved including generated", sum(solved(r) and not selected(r)["generated"][1]
                                                for r in completed if "generated" in selected(r)))
        print(arm, "accepted but failed", [r["issue"] for r in completed
              if r["summary"]["accepted"] and not solved(r)], "rejected but solved",
              [r["issue"] for r in completed if not r["summary"]["accepted"] and solved(r)])
        if arm == "challenge":
            print("Selected", {role: [r["issue"] for r in completed if r["summary"]["selected"] == role]
                               for role in ROLES[arm]})
            print("Solved beyond both editors", [r["issue"] for r in completed
                  if solved(r) and not solved(r, "A") and not solved(r, "B")])
            print("Challenge totals", {k: sum(r["summary"][k] for r in completed)
                  for k in ("author_valid", "disagreements", "resolved")})
    pairs = {(r["issue"], r["arm"]): r for r in rows}
    print("Issue, arm, withheld passed, generated misses, inputs, selected, seconds")
    for i in lab.IDS:
        for arm in ARMS:
            row = pairs[i, arm]
            g = selected(row)
            if not g:
                print(lab.project.key(i), arm, "incomplete")
                continue
            generated = g.get("generated")
            print(lab.project.key(i), arm, f'{g["withheld"][0]}/{sum(g["withheld"])}',
                  generated[1] if generated else "-", sum(generated) if generated else "-",
                  row["summary"]["selected"], round(row["seconds"], 1))


def report(title, rows):
    pairs = {(r["issue"], r["arm"]):r for r in rows}
    issues = sorted({r["issue"] for r in rows})
    differences = [int(solved(pairs[i, "challenge"]))-int(solved(pairs[i, "ordinary"])) for i in issues]
    wins, losses = differences.count(1), differences.count(-1)
    n = wins + losses
    p = min(1, 2*sum(math.comb(n, k) for k in range(min(wins, losses)+1))/2**n)
    print(title, "challenge wins/losses/ties", wins, losses, len(issues)-n, "exact two-sided p", p)
    for label in (*ARMS, "solo"):
        arm = "ordinary" if label == "solo" else label
        role = "solo" if label == "solo" else None
        group = [pairs[i,arm] for i in issues]
        grades = [selected(r,role) for r in group if selected(r,role)]
        meters = [c for r in group for c in r["usage"]["usage"] if not role or c["role"] == role]
        seconds = [r["seconds"] for r in group] if not role else [c["seconds"] for c in meters]
        print(label, dict(fixes=sum(solved(r,role) for r in group), public=sum(g["public"] for g in grades),
                          withheld=sum(g["withheld"][0] for g in grades),
                          generated=sum(g.get("generated", [0])[0] for g in grades),
                          cases=sum(sum(g.get("generated", [])) for g in grades),
                          regressions=sum(g["existing"][1] for g in grades), calls=len(meters),
                          seconds=round(sum(seconds),3), median=round(statistics.median(seconds),3),
                          units=lab.run.combine_usage(meters)["units"]))


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--grade":
        folder, controls = (Path(x).resolve() for x in sys.argv[2:])
        data = grade(folder, controls)
        lab.save(folder / "results.json", data)
    elif len(sys.argv) == 1:
        data = lab.read(HERE / "results.json")
    else:
        sys.exit("usage: audit.py [--grade RUN_DIRECTORY CONTROLS]")
    audit(data)
