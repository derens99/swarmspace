"""Audit the frozen Luna validation trials. No execution of probes in offline mode."""
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import runpy
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
PRIOR = runpy.run_path(str(HERE.parent / "experiments/audit.py"))
CASES = PRIOR["CASES"]
BATCH = tuple(CASES)
HARD = ("B03", "B05", "B06", "B18")
ROLES = ["editor", "experiment", "validator", "repair"]
EXPECTED = {("validated-4", 1)} | {("validation-4", 100 * rep + int(k[1:]))
                                  for rep in (1, 2, 3) for k in HARD}


def read(path):
    return json.loads(path.read_text())


def archive(folder, reference):
    """Run isolated reference checks after all measurements are complete."""
    plan = read(folder / "plan.json")
    assert plan["model"] == "gpt-6-luna" and plan["limits"] == [360, 4_000_000]
    assert plan["base"] == PRIOR["PROFILE"]["base"] and set(plan["labels"]) == {
        f"{rep}-{arm}" for arm, rep in EXPECTED}
    assert len(plan["labels"]) == len(EXPECTED)
    assert all((folder / label / "result.json").is_file() for label in plan["labels"])
    rows = []
    for label in plan["labels"]:
        root = folder / label
        row = read(root / "result.json")
        assert label == f'{row["rep"]}-{row["arm"]}'
        rows.append(row)
        row["meters"] = [read(p) for p in sorted(root.glob("calls/*/meter.json"))]
        row["invalid_validator_array"] = (
            "swarm: ignoring invalid experiment validation array" in (root / "goal.err").read_text()
        )
        (session,) = root.glob("home/goals/goal-*")
        probes = session / "run/probes.json"
        original = session / "run/challenge.json"
        tests = read(probes)
        keys = tests["ids"]
        assert tests["tip"] == row["initial_tip"] and read(original)["tests"] == tests["authors"][0]
        for stage, (attempt, commit) in enumerate((("run", "initial_tip"), ("repair", "tip"))):
            report = read(session / attempt / "experiments.json")
            assert report["tip"] == row[commit]
            assert report["hash"] == sha256(probes.read_bytes()).hexdigest()
            assert report["challenge_hash"] == sha256(original.read_bytes()).hexdigest()
            assert report["validation"] == row["validation"][stage]
            assert [{k: v for k, v in p.items() if k != "detail"} for p in report["rows"]] == row["probes"][stage]
        row["initial_misses"] = PRIOR["grades"](root, "initial", keys)
        row["misses"] = PRIOR["grades"](root, "final", keys)
        policy = read(root / "policy.json")
        assert policy["experiment"]["validate"] and keys == [c["name"] for c in policy["checks"]]
        assert tuple(keys) == keys_for(row)
        assert set(row["changed"]) <= set(policy["work_paths"])
        row["reference"] = []
        for i, (key, quote) in enumerate(zip(keys, tests["quotes"], strict=True)):
            proposal, witness, control = (a[i] for a in tests["authors"])
            if witness is not None:
                assert quote and 8 <= len(quote.encode()) <= 300
                assert quote in policy["checks"][i]["example"] and control
                assert all("".join(witness.split()) != "".join(s.split()) for s in (proposal, control))
            else:
                assert quote is None and control is None
            for role, text in enumerate((proposal, witness, control)):
                if text is None:
                    continue
                assert 0 < len(text.encode()) <= 2048
                proc = subprocess.run([shutil.which("uv"), "run", "-q", "--offline", "--no-project",
                                       "--python", str(folder / "env/bin/python"), "python", "-I", "-S", "-B",
                                       str(PRIOR["EXECUTOR"])], input=text.encode(), cwd=reference, timeout=10,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                row["reference"].append(dict(id=key, author=role, code=proc.returncode,
                                             sha256=sha256(text.encode()).hexdigest()))
    return rows


def classify(outcomes, key):
    proposal, witness, control = (outcomes.get((key, i)) for i in range(3))
    if proposal != "reproduced":
        return "unconfirmed"
    if control is None:
        return "rejected"
    if control != "pass":
        return "bad_control"
    return "corroborated" if witness == "reproduced" else "unsupported"


def keys_for(row):
    return BATCH if row["arm"] == "validated-4" else (f"B{row['rep']%100:02}",)


def audit(row):
    keys = keys_for(row)
    meters = row["meters"]
    assert row["calls"] == 4 and row["roles"] == [m["role"] for m in meters] == ROLES
    for m in meters:
        assert m["known"] and m["model"] == "gpt-6-luna" and m["effort"] == "medium"
        assert m["returncode"] == m["cache_write"] == 0 and 0 <= m["cached"] <= m["input"]
        assert m["units"] == 10*m["input"] - 9*m["cached"] + 50*m["output"]
    for field in ("input", "cached", "output", "units"):
        assert sum(m[field] for m in meters) == row[field]
    assert row["units"] <= 4_000_000 and row["seconds"] <= 360
    refs = {(p["id"], p["author"]): p["code"] for p in row["reference"]}
    assert len(refs) == len(row["reference"])
    assert set(refs.values()) <= {0, 1, 2}
    if row["invalid_validator_array"]:
        assert all(author == 0 for _, author in refs)
    for k in keys:
        assert ((k, 1) in refs) == ((k, 2) in refs)
        if (k, 1) in refs:
            assert (k, 0) in refs
    assert len(row["probes"]) == len(row["validation"]) == 2
    stats = []
    for stage, prefix in enumerate(("initial_", "")):
        codes = row[prefix + "codes"]
        misses = row[prefix + "misses"]
        assert set(codes) == {"gate", *keys, *("private-"+k for k in keys)}
        assert codes["gate"] == 0 and set(codes.values()) <= {0, 1} and set(misses) == set(keys)
        for k in keys:
            assert len(set(misses[k])) == len(misses[k]) and set(misses[k]) <= set(CASES[k])
            assert codes["private-"+k] == bool(misses[k])
        passed = [k for k in keys if codes[k] == 0]
        solved = [k for k in passed if not misses[k]]
        stats.append((len(passed), sum(len(CASES[k])-len(misses[k]) for k in keys), solved))
        outcomes = {}
        for p in row["probes"][stage]:
            key = p["id"], p["author"]
            assert key not in outcomes and key[0] in keys and key[1] in (0,1,2)
            code, repeat = p["code"], p["repeat"]
            assert (code == 1) == (repeat is not None)
            outcome = {(0,None): "pass", (1,1): "reproduced", (1,0): "unstable"}.get((code,repeat), "error")
            assert outcome == p["outcome"]
            outcomes[key] = outcome
        assert set(outcomes) == set(refs)
        assert row["validation"][stage] == [classify(outcomes,k) for k in keys]
    assert row["public"] == passed and row["solved"] == solved
    print(row["rep"],row["arm"],row["seconds"],row["units"]/1e8,stats,row["validation"][0])
    return stats


def summarize(rows):
    assert len(rows) == len(EXPECTED) and {(r["arm"], r["rep"]) for r in rows} == EXPECTED
    scores = {row["rep"]:audit(row) for row in rows}
    for group in (*HARD, "focused", "all"):
        batch = [r for r in rows if group == "all" or
                 (r["arm"] == "validation-4" and (group == "focused" or group in keys_for(r)))]
        print(group, "seconds", round(sum(r["seconds"] for r in batch),2),
              "USD", sum(r["units"] for r in batch)/1e8,
              "tests", [sum(scores[r["rep"]][i][1] for r in batch) for i in range(2)],
              "fixes", [sum(len(scores[r["rep"]][i][2]) for r in batch) for i in range(2)])
    print("USD by role", {role:sum(m["units"] for r in rows for m in r["meters"] if m["role"]==role)/1e8
                          for role in ROLES})
    print("Malformed validator replies", [r["rep"] for r in rows if r["invalid_validator_array"]])
    counts = Counter()
    for r in rows:
        refs = {(p["id"],p["author"]): p["code"] for p in r["reference"]}
        for p in r["probes"][0]:
            if p["author"] == 0 and p["outcome"] == "reproduced":
                key = p["id"]
                status = r["validation"][0][keys_for(r).index(key)]
                counts[status,refs[key,0],refs.get((key,1)),refs.get((key,2))] += 1
    print("Decisions by status, proposal, witness and control reference codes", counts)
    print("Tokens", {k:sum(r[k] for r in rows) for k in ("input", "cached", "output")})
    print("Proposals repeated / passing reference", sum(counts.values()),
          sum(n for (_, code, _, _), n in counts.items() if code == 0))
    print("Witnesses forwarded / passing reference",
          sum(n for (status, *_), n in counts.items() if status == "corroborated"),
          sum(n for (status, _, code, _), n in counts.items() if status == "corroborated" and code == 0))


if __name__ == "__main__":
    path = HERE / "results.json"
    if len(sys.argv) == 4 and sys.argv[1] == "--archive":
        data = archive(Path(sys.argv[2]).resolve(), Path(sys.argv[3]).resolve())
        summarize(data)
        with tempfile.NamedTemporaryFile("w", dir=HERE, delete=False) as tmp:
            json.dump(data, tmp, indent=2)
            tmp.write("\n")
        Path(tmp.name).replace(path)
    elif len(sys.argv) == 1:
        summarize(read(path))
    else:
        sys.exit("usage: audit.py [--archive folder reference]")
