"""Score private Luna repair exports or audit the text-only archive offline."""
from collections import Counter
from pathlib import Path
import re
import runpy
import shutil
import sys
import tempfile

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "protocols"))
import luna_debate as lab
import luna_width as width

prior = runpy.run_path(str(HERE.parent / "luna-width/audit.py"))
counts = prior["counts"]
baseline = lab.read(HERE.parent / "luna-width/results.json")
KEYS = ("B03", "B06", "B18")


def cases(key):
    return lab.project.PROFILE["tasks"][int(key[1:])-1]["cases"]


def score(root, tree, scripts, key):
    root.mkdir()
    private = "private-" + key
    codes = {kind: lab.project.probe(root, tree, scripts, kind, "check")
             for kind in ("gate", key, private)}
    if codes[key] not in (0, 1):
        raise ValueError(f"invalid public status in {root}")
    if codes["gate"] == 2 and codes[key] == 1:
        # A broken module is a failed submission, distinct from an
        # infrastructure error or an actual count of failed assertions.
        path, = lab.PATHS[int(key[1:])]
        try:
            compile((tree / path).read_bytes(), path, "exec")
        except SyntaxError as error:
            return dict(public=False, passed=0, failed=len(cases(key)), regressions=None,
                        missed=cases(key), invalid=f"{type(error).__name__} at line {error.lineno}")
    expected = baseline["sizes"]
    passed, failed = counts(root / "check-gate.log", codes["gate"])
    if passed + failed != expected["gate"]:
        raise ValueError(f"incomplete regression suite in {root}")
    good, bad = counts(root / f"check-{private}.log", codes[private])
    if good + bad != expected[private]:
        raise ValueError(f"incomplete withheld cases in {root}")
    lines = (root / f"check-{private}.log").read_text().splitlines()
    missed = [case for case in cases(key)
              if any(line.startswith("FAILED ") and line.split()[1].endswith(case) for line in lines)]
    if len(missed) != bad:
        raise ValueError(f"unexpected failed case names in {root}")
    return dict(public=codes[key] == 0, passed=good, failed=bad, regressions=failed, missed=missed)


def graded(folder, source, controls):
    data = lab.read(folder / "frozen.json")
    assert data["plan"] == lab.PLAN and list(data["records"]) == lab.ORDER
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        work = Path(tmp)
        lab.project.unpack(source, lab.BASE, work / "original", "tests")
        shutil.copytree(controls / "grader", work / "grader")
        grader = baseline["plan"]["grader"]
        assert all(lab.run.digest(work / k) == v for k, v in grader.items())
        scripts = lab.project.checks(work, folder / "env/bin/python", width.IDS)
        data["controls"] = {}
        for name in ("base", "reference"):
            tree = work / name
            lab.project.unpack(source, lab.BASE, tree, "boltons")
            if name == "reference":
                for path in width.paths(width.IDS):
                    shutil.copyfile(controls / "reference" / path, tree / path)
            for key in KEYS:
                result = score(work / f"{name}-{key}", tree, scripts, key)
                assert result["regressions"] == 0
                assert (name == "base") == (not result["public"]) == bool(result["failed"])
                data["controls"][name + "-" + key] = result
        print("controls qualified", flush=True)
        for seed, record in data["records"].items():
            root = folder / seed
            path, _ = lab.info(seed)
            key = seed.split("-")[1]
            assert record["panel"] == lab.read(root / "panels.json")
            for j, row in enumerate([None, *record["results"]]):
                tree = work / f"export-{seed}-{j}"
                shutil.copytree(root / "seed", tree)
                if row is not None:
                    submission = root / f"edit-{row['arm']}-{row['n']}"
                    assert lab.read(submission / "frozen.json") == row
                    code = lab.export_module(submission / "tree", path)
                    assert lab.digest(code) == row["output"]
                    (tree / path).write_text(code)
                before = lab.run.digest(tree / path)
                result = score(work / f"grade-{seed}-{j}", tree, scripts, key)
                assert before == lab.run.digest(tree / path)
                if row is None:
                    record["seed"] = result
                else:
                    row["score"] = result
                shutil.rmtree(tree)
            print(seed, [(r["arm"], r["n"], r["score"]["passed"], r["score"]["regressions"])
                         for r in record["results"]], flush=True)
            lab.save(root / "graded.json", record)
    return data


def solved(score):
    return score["public"] and not score["failed"] and score["regressions"] == 0


def verdict(text):
    match = re.match(r"^[^a-zA-Z]*(AMEND|DEFEND|REJECT)\b", text.upper())
    return match.group(1) if match else "other"


def panel_calls(panel, arm, n):
    if n == 1:
        return []
    return panel["drafts"][:n-1] + panel[arm][:n-1]


def validate_score(score, key):
    assert type(score["public"]) is bool
    assert min(score["passed"], score["failed"]) >= 0
    assert score["passed"] + score["failed"] == baseline["sizes"]["private-" + key]
    if "invalid" in score:
        assert score["regressions"] is None and not score["public"] and score["passed"] == 0
    else:
        assert 0 <= score["regressions"] <= baseline["sizes"]["gate"]
    assert len(set(score["missed"])) == len(score["missed"]) == score["failed"]
    assert set(score["missed"]) <= set(cases(key))


def validate_call(record, role):
    meter = record["meter"]
    assert meter["model"] == lab.MODEL and meter["effort"] == "medium"
    assert meter["role"] == role
    if meter["returncode"]:
        assert not meter["known"] and meter["turns"] == 0
        assert role == "editor" or record["answer"] == "[No response received.]"
    else:
        assert meter["turns"] == 1
    assert meter["input"] >= meter["cached"] >= 0 and meter["output"] >= meter["reasoning"] >= 0
    assert meter["cache_write"] == 0
    if meter["known"]:
        assert lab.run.combine_usage([meter])["known"]
    else:
        assert meter["units"] is None
    assert re.fullmatch("[a-f0-9]{64}", record["prompt"])
    if record["interval"] is not None:
        left, right = record["interval"]
        assert 0 < left < right and abs((right-left)/1e9 - meter["seconds"]) < 1
    if role == "editor":
        assert record["answer"] is None
    else:
        assert 0 < len(record["answer"]) <= 1100


def validate(data):
    assert data["plan"] == lab.PLAN and list(data["records"]) == lab.ORDER
    for key in KEYS:
        for name in ("base", "reference"):
            score = data["controls"][name + "-" + key]
            validate_score(score, key)
            assert score["regressions"] == 0
            assert (name == "base") == (not score["public"]) == bool(score["failed"])
    for seed, record in data["records"].items():
        key = seed.split("-")[1]
        path, _ = lab.info(seed)
        original, = (r for r in baseline["trials"] if r["rep"] == int(seed[1]) and r["width"] == 20)
        assert lab.SEEDS[seed]["blob"] == original["blobs"][path]
        assert record["seed"] == original["grade"][key] | {"regressions": 0, "missed": record["seed"]["missed"]}
        validate_score(record["seed"], key)
        assert not solved(record["seed"])
        panel = record["panel"]
        assert set(panel) == {"drafts", *lab.ARMS}
        for label, calls in panel.items():
            assert len(calls) == 19
            for c in calls:
                validate_call(c, "proposal" if label == "drafts" else label)
        rows = record["results"]
        assert [(r["arm"], r["n"]) for r in rows] == lab.assignments(seed)
        for row in rows:
            n, arm = row["n"], row["arm"]
            validate_call(row["call"], "editor")
            assert row["input"] == lab.digest(lab.packet(panel, arm, n))
            assert len(panel_calls(panel, arm, n)) + 1 == 2*n-1
            validate_score(row["score"], key)
            assert re.fullmatch("[a-f0-9]{64}", row["output"])
            if not row["patch"]:
                assert row["score"] == record["seed"]
            else:
                assert row["patch"].startswith(f"--- a/{path}\n+++ b/{path}\n")


def compare(left, right):
    pairs = [(int(solved(a["score"])), int(solved(b["score"]))) for a, b in zip(left, right, strict=True)]
    return sum(a > b for a, b in pairs), sum(a < b for a, b in pairs), sum(a == b for a, b in pairs)


def complete(rec, n):
    # Drop the entire pair for a missing contribution on either side.
    for arm in lab.ARMS:
        row, = (r for r in rec["results"] if r["arm"] == arm and r["n"] == n)
        for c in [row["call"], *panel_calls(rec["panel"], arm, n)]:
            if c["meter"]["returncode"] or c["answer"] == "[No response received.]":
                return False
    return True


def paired_summary(records, lookup, complete_only=False):
    pairs = []
    for n in lab.WIDTHS[1:]:
        for j, rec in enumerate(records):
            if complete_only and not complete(rec, n):
                continue
            pairs.append((lookup["cross", n][j], lookup["self", n][j]))
    if not pairs:
        return None
    left, right = zip(*pairs)
    def totals(rows):
        return (sum(solved(r["score"]) for r in rows), sum(r["score"]["passed"] for r in rows),
                sum(not r["patch"] for r in rows))
    return dict(pairs=len(pairs), cross=totals(left), self=totals(right), outcomes=compare(left, right))


def audit(data):
    validate(data)
    records = list(data["records"].values())
    calls = []
    for rec in records:
        for group in rec["panel"].values():
            calls.extend(group)
        calls.extend(row["call"] for row in rec["results"])
    print("actual calls", len(calls), "uncertain usage", sum(not c["meter"]["known"] for c in calls))
    print("failed calls", sum(bool(c["meter"]["returncode"]) for c in calls))
    for arm in lab.ARMS:
        print(arm, Counter(verdict(c["answer"]) for rec in records for c in rec["panel"][arm]))
    lookup = {}
    for arm, n in lab.assignments(lab.ORDER[0]):
        rows = [next(r for r in rec["results"] if (r["arm"], r["n"]) == (arm, n)) for rec in records]
        lookup[arm, n] = rows
        scores = [r["score"] for r in rows]
        passed = [s["passed"] for s in scores]
        changes = [(set(rec["seed"]["missed"]), set(s["missed"])) for rec, s in zip(records, scores)]
        print(arm, n, "solved", sum(map(solved, scores)), "cases", sum(passed), passed,
              "public", sum(s["public"] for s in scores), "regressed", sum(bool(s["regressions"]) for s in scores),
              "invalid", sum("invalid" in s for s in scores),
              "gained", sum(len(a-b) for a, b in changes), "lost", sum(len(b-a) for a, b in changes),
              "unchanged", sum(not r["patch"] for r in rows))
        if arm == "cross":
            ok = [j for j, rec in enumerate(records) if complete(rec, n)]
            print(" wins/losses/ties vs self", compare(rows, lookup["self", n]),
                  "vs solo", compare(rows, lookup["solo", 1]),
                  "complete vs self", compare([rows[j] for j in ok], [lookup["self", n][j] for j in ok]))
    print("all pairs", paired_summary(records, lookup))
    print("complete pairs", paired_summary(records, lookup, complete_only=True))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("audit requires assertions")
    if len(sys.argv) == 1:
        audit(lab.read(HERE / "results.json"))
    elif len(sys.argv) == 5 and sys.argv[1] == "--grade":
        folder, source, controls = [Path(p).resolve() for p in sys.argv[2:]]
        lab.prepare(folder, source)
        data = graded(folder, source, controls)
        lab.save(folder / "results.json", data)
        audit(data)
    else:
        sys.exit("usage: audit.py [--grade RUN_DIRECTORY BASE_REPOSITORY PRIVATE_CONTROLS]")
