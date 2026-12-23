"""Audit the archive offline or grade new frozen candidates outside model sessions."""
from pathlib import Path
import json
import os
import re
import shlex
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "protocols"))
import luna_challenge as lab


def counts(path, code):
    last = path.read_text().splitlines()[-1]
    groups = {k: int(n) for n, k in re.findall(r"(\d+) (passed|failed|skipped|errors?)\b", last)}
    passed, failed = groups.get("passed", 0), groups.get("failed", 0)
    assert passed + failed == sum(groups.values()) > 0 and code == int(failed > 0), last
    return [passed, failed]


def grade(folder, controls):
    os.environ["UV_CACHE_DIR"] = str(folder / "cache")
    plan = lab.read(folder / "plan.json")
    rows = lab.read(folder / "frozen.json")
    assert plan["base"] == lab.BASE and plan["adapter"] == lab.run.digest(lab.PROBE)
    assert plan["binary"] == lab.run.digest(folder / "swarm")
    scripts = lab.project.checks(controls, folder / "env/bin/python", list(lab.DOMAINS))
    root = folder / "grades"
    root.mkdir(exist_ok=True)

    def score(tree, i, label):
        key = lab.project.key(i)
        private = "private-" + key
        def check(name):
            return lab.project.probe(root, tree, scripts, name, label)
        gate = counts(root / f"{label}-gate.log", check("gate"))
        public = check(key)
        assert public in (0, 1)
        held = counts(root / f"{label}-{private}.log", check(private))
        assert check("generated") == 0
        lines = (root / f"{label}-generated.log").read_text().splitlines()
        observations = [json.loads(line) for line in lines]
        assert [r[0] for r in observations] == inputs
        assert all(r[1] == "ok" for r in observations)
        passed = sum(r[1] == r[2] for r in observations)
        return dict(existing=gate, public=not public, withheld=held, generated=[passed, len(inputs)-passed])

    controls_grade = {}
    diagnostics = shlex.quote(str(root / "generated.err"))
    for i in lab.DOMAINS:
        key = lab.project.key(i)
        treatment = folder / f"{key}-challenge"
        evidence = lab.read(treatment / "out/evidence.json")
        inputs = [r["case"] for r in evidence]
        assert len({tuple(v) for v in inputs}) == len(inputs)
        scripts["generated"] = (lab.project.command(folder / "env/bin/python", str(lab.PROBE), str(i)).replace("uv run ", "uv run --quiet ").rstrip()
                                + f" 2>{diagnostics} <<'CASES'\n" + json.dumps(inputs) + "\nCASES\n")
        for name in ("base", "reference"):
            label = key + "-" + name
            with tempfile.TemporaryDirectory(dir=root) as tmp:
                tree = Path(tmp) / "tree"
                lab.project.unpack(treatment / "repo", lab.BASE, tree, "boltons")
                path, = lab.PATHS[i]
                if name == "reference":
                    (tree / path).write_bytes((controls / name / path).read_bytes())
                g = controls_grade[label] = score(tree, i, label)
                assert not g["existing"][1] and g["public"] == (name == "reference")
                assert bool(g["withheld"][1]) == (name == "base")
        for row in rows:
            if i != row["issue"]:
                continue
            trial = folder / f"{key}-{row['arm']}"
            assert row == lab.read(trial / "frozen.json")
            data = row["summary"]
            assert lab.read(trial / "out/summary.json") == data
            row["grades"] = {}
            for candidate in data["candidates"]:
                role = candidate["role"]
                patch = trial / "out" / (role + ".patch")
                if role == data["selected"]:
                    assert patch.read_bytes() == (trial / "out/selected.patch").read_bytes()
                with tempfile.TemporaryDirectory(dir=root) as tmp:
                    tree = Path(tmp) / "tree"
                    lab.project.unpack(trial / "repo", lab.BASE, tree, "boltons")
                    if patch.stat().st_size:
                        lab.run.git(tree, "apply", "--whitespace=nowarn", str(patch))
                    assert lab.run.digest(tree / path) == candidate["sha256"]
                    g = score(tree, i, trial.name + "-" + role)
                    assert lab.run.digest(tree / path) == candidate["sha256"]
                    row["grades"][role] = g
                    print(trial.name, role, g, flush=True)
            if row["arm"] == "challenge":
                row["plan"] = lab.read(trial / "out/properties.json")
                assert len(evidence) == data["cases"]
                assert all(r["expected"] == "ok" for r in evidence)
                different = [r for r in evidence if r["observations"][0] != r["observations"][1]]
                assert data["disagreements"] == len(different)
                selected = ["A", "B", "synthesis"].index(data["selected"])
                assert data["resolved"] == sum(r["observations"][selected] == "ok" for r in different)
                witnesses = {}
                for item in evidence:
                    outcomes = item["observations"]
                    if outcomes != ["ok"] * 3:
                        pattern = "".join("P" if v == "ok" else "F" for v in outcomes)
                        bucket = witnesses.setdefault(pattern, dict(count=0, example=item))
                        bucket["count"] += 1
                row["witnesses"] = witnesses
                row["evidence_sha256"] = lab.run.digest(treatment / "out/evidence.json")
    return dict(protocol=plan, controls=controls_grade, rows=rows)


def audit(data):
    plan = data["protocol"]
    assert plan["base"] == lab.BASE and plan["adapter"] == lab.run.digest(lab.PROBE)
    assert plan["order"] == [list(pair) for pair in lab.ORDER]
    assert plan["order"] == [[r["issue"], r["arm"]] for r in data["rows"]]
    totals = {}
    for row in data["rows"]:
        summary = row["summary"]
        usage = row["usage"]
        assert usage["calls"] == len(usage["usage"]) == 4
        meter = lab.run.combine_usage(usage["usage"])
        assert meter["known"] and meter["units"] == usage["units"]
        assert row["budget"] == (row["seconds"] <= plan["limits"][0] and meter["units"] <= plan["limits"][1])
        ref = data["controls"][lab.project.key(row["issue"]) + "-reference"]
        for candidate in summary["candidates"]:
            g = row["grades"][candidate["role"]]
            for name in ("existing", "withheld", "generated"):
                assert sum(g[name]) == sum(ref[name])
            assert candidate["gate"] == (not g["existing"][1] and g["public"])
            if row["arm"] == "challenge":
                assert g["generated"] == [candidate["passed"], candidate["failed"]]
        if row["arm"] == "challenge":
            for j, role in enumerate(("A", "B", "synthesis")):
                failed = sum(w["count"] for k, w in row["witnesses"].items() if k[j] == "F")
                assert failed == row["grades"][role]["generated"][1]
        selected = row["grades"][summary["selected"]]
        submissions = [(row["arm"], selected)]
        if row["arm"] == "ordinary":
            submissions.append(("solo", row["grades"]["solo"]))
        for arm, g in submissions:
            t = totals.setdefault(arm, dict(solved=0, withheld=0, generated=0, regressions=0, units=0, seconds=0))
            calls = [c for c in usage["usage"] if arm != "solo" or c["role"] == "solo"]
            t["units"] += sum(c["units"] for c in calls)
            t["seconds"] += row["seconds"] if arm != "solo" else calls[0]["seconds"]
            t["solved"] += int(g["public"] and not g["existing"][1] and not g["withheld"][1] and row["budget"])
            t["withheld"] += g["withheld"][0]
            t["generated"] += g["generated"][0]
            t["regressions"] += g["existing"][1]
        print(row["issue"], row["arm"], summary["selected"], selected,
              row["seconds"], meter["units"], "accepted", summary["accepted"])

    for arm, values in totals.items():
        print(arm, values)


if __name__ == "__main__":
    if len(sys.argv) == 4 and sys.argv[1] == "--grade":
        folder, controls = (Path(x).resolve() for x in sys.argv[2:])
        data = grade(folder, controls)
        lab.save(folder / "results.json", data)
    else:
        data = lab.read(HERE / "results.json")
        replay = lab.read(HERE / "stream-replay.json")["summary"]
        initial = next(r["summary"] for r in data["rows"] if r["issue"] == 18 and r["arm"] == "challenge")
        assert [c["sha256"] for c in initial["candidates"]] == [c["sha256"] for c in replay["candidates"]]
        assert replay["author_valid"] and replay["cases"] - initial["cases"] == 480
        assert replay["resolved"] == replay["disagreements"] == 808
        assert replay["accepted"] and replay["candidates"][2]["passed"] == replay["cases"]
    audit(data)
