"""Audit scored submissions using only the recorded grades and usage.

With --archive, collect the live records and cross-check the generated tests
against the upstream reference *after* submissions have been frozen.
"""
from collections import Counter
from hashlib import sha256
import json
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

HERE = Path(__file__).resolve().parent
BENCH = HERE.parents[2]
EXECUTOR = BENCH / "protocols/isolated_probe.py"
PROFILE = json.loads((BENCH / "real-repo/boltons.json").read_text())
KEYS = ("B01", "B02", "B03", "B05", "B06", "B18")
CASES = {k: [node.split("::")[-1] for node in PROFILE["tasks"][int(k[1:])-1]["cases"]]
         for k in KEYS}


def grades(root, label, keys):
    misses = {}
    for key in keys:
        text = (root / f"{label}-private-{key}.log").read_text()
        counts = {k: int(v) for v, k in re.findall(r"(\d+) (passed|failed)", text.splitlines()[-1])}
        assert sum(counts.values()) == len(CASES[key])
        misses[key] = [case for case in CASES[key] if any(
            line.startswith("FAILED ") and line.split()[1].endswith("::" + case)
            for line in text.splitlines())]
        assert len(misses[key]) == counts.get("failed", 0)
    return misses


def archive(folder, reference):
    trials = []
    for path in sorted(folder.glob("*-*-4/result.json")):
        root = path.parent
        row = json.loads(path.read_text())
        if row["arm"] == "interrupted":
            trials.append(row)
            continue
        if row["arm"] not in ("experiment-4", "focused-4", "challenge-4", "replay-4", "retry-4", "confirm-4"):
            continue
        (probes,) = root.glob("home/goals/goal-*/run/probes.json")
        submitted = json.loads(probes.read_text())
        keys = submitted["ids"]
        assert submitted["tip"] == row["initial_tip"]
        row["initial_misses"] = grades(root, "initial", keys)
        row["misses"] = grades(root, "final", keys)
        row["meters"] = [json.loads(p.read_text()) for p in sorted(root.glob("calls/*/meter.json"))]
        row["reference"] = []
        for index, author in enumerate(submitted["authors"]):
            for key, source in zip(keys, author, strict=True):
                if source is None:
                    continue
                assert 0 < len(source.encode()) <= 2048
                proc = subprocess.run([shutil.which("uv"), "run", "-q", "--offline", "--no-project",
                                       "--python", str(folder/"env/bin/python"), "python", "-I", "-S", "-B",
                                       str(EXECUTOR)], input=source.encode(), cwd=reference, timeout=10,
                                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                row["reference"].append(dict(id=key, author=index, code=proc.returncode,
                                             sha256=sha256(source.encode()).hexdigest()))
        trials.append(row)
    return trials


def audit(row):
    if row["arm"] == "interrupted":
        assert row["units"] == sum(m["units"] for m in row["meters"])
        assert all(m["known"] and m["model"] == "gpt-6-luna" and m["cache_write"] == 0
                   for m in row["meters"])
        print("Interrupted before repair", row["units"]/1e8)
        return
    keys = KEYS if row["arm"] in ("experiment-4","replay-4") else (f"B{row['rep']:02}",)
    calls = row["meters"]
    assert row["calls"] == len(calls) and row["roles"] == [m["role"] for m in calls]
    if row["arm"] in ("replay-4", "retry-4"):
        assert row["roles"] == ["repair"]
    else:
        assert row["roles"] in (["editor", "experiment", "experiment", "repair"],
                                ["editor", "experiment", "experiment"])
    for meter in calls:
        assert meter["known"] and meter["model"] == "gpt-6-luna" and meter["effort"] == "medium"
        assert meter["returncode"] == meter["cache_write"] == 0
        assert meter["units"] == 10 * meter["input"] - 9 * meter["cached"] + 50 * meter["output"]
    for field in ("input", "cached", "output", "units"):
        assert sum(m[field] for m in calls) == row[field]
    assert row["units"] <= 4_000_000 and row["seconds"] <= 360
    stats = []
    for prefix in ("initial_", ""):
        codes = row[prefix+"codes"]
        misses = row[prefix+"misses"]
        assert set(codes) == {"gate", *keys, *("private-"+k for k in keys)}
        assert codes["gate"] == 0 and set(codes.values()) <= {0, 1}
        assert set(misses) == set(keys)
        for k in keys:
            assert len(set(misses[k])) == len(misses[k]) and set(misses[k]) <= set(CASES[k])
            assert codes["private-"+k] == bool(misses[k])
        passed = [k for k in keys if codes[k] == 0]
        solved = [k for k in passed if not misses[k]]
        stats.append((len(passed), sum(len(CASES[k])-len(misses[k]) for k in keys), solved))
    assert row["solved"] == solved and row["public"] == passed
    results = Counter()
    for before, after, ref in zip(*row["probes"], row["reference"], strict=True):
        for key in ("id", "author"):
            assert before[key] == after[key] == ref[key]
        for outcome in (before, after):
            assert (outcome["outcome"] == "reproduced") == (outcome["code"] == outcome["repeat"] == 1)
        results[before["outcome"], after["outcome"], ref["code"]] += 1
    print(row["rep"], row["arm"], row["seconds"], f'${row["units"]/1e8:.8f}', stats, dict(results))


def summarize(rows):
    for row in rows:
        audit(row)
        if row["arm"] in ("replay-4", "retry-4"):
            origin = "experiment-4" if row["arm"] == "replay-4" else "challenge-4"
            original, = [r for r in rows if r["arm"] == origin and r["rep"] == row["rep"]]
            assert original["initial_codes"] == row["initial_codes"]
            assert original["probes"][0] == row["probes"][0]
            assert original["reference"] == row["reference"]
            path_units = original["units"] - original["meters"][-1]["units"] + row["units"]
            print("Four-role estimate USD", path_units / 1e8, "including both repairs USD",
                  (original["units"] + row["units"]) / 1e8)
    comparisons = [(probe, ref) for row in rows
                   if row["arm"] in ("experiment-4", "focused-4", "challenge-4")
                   for probe, ref in zip(row["probes"][0], row["reference"], strict=True)]
    failures = [ref for probe, ref in comparisons if probe["outcome"] == "reproduced"]
    print("Before replays and confirmation", len(comparisons), "probes", len(failures),
          "reproduced failures", sum(ref["code"] == 1 for ref in failures), "also failed on reference")
    for group in ("experiment-4", "focused-4", "challenge-4", "replay-4", "retry-4", "confirm-4", "all"):
        batch = [r for r in rows if group in ("all", r["arm"])]
        print(group, "calls", sum(len(r["meters"]) for r in batch), "total USD", sum(r["units"] for r in batch)/1e8,
              "roles", {role: sum(m["units"] for r in batch for m in r["meters"] if m["role"] == role)/1e8
                        for role in ("editor", "experiment", "repair")})


if __name__ == "__main__":
    path = HERE/"results.json"
    if len(sys.argv) == 4 and sys.argv[1] == "--archive":
        data = archive(Path(sys.argv[2]).resolve(), Path(sys.argv[3]).resolve())
        summarize(data)
        with tempfile.NamedTemporaryFile("w", dir=HERE, delete=False) as tmp:
            json.dump(data, tmp, indent=2)
            tmp.write("\n")
        Path(tmp.name).replace(path)
    elif len(sys.argv) == 1:
        summarize(json.loads(path.read_text()))
    else:
        sys.exit("usage: audit.py [--archive folder reference]")
