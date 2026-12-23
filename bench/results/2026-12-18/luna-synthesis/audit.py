"""Check the frozen synthesis report offline, or grade a completed live batch."""
from collections import Counter
import hashlib
import json
from pathlib import Path
import re
import sys
import tempfile
import time

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[2] / "protocols"))
import synthesis as s

CHECKS = ("gate", "B03", "private-B03")
CASES = [node.split("::")[-1] for node in s.project.PROFILE["tasks"][2]["cases"]]
ORDER = [(i, arm) for i, (_, _, arms) in enumerate(s.ROUNDS, 1) for arm in arms]
ARMS = ("solo", "off", "adaptive")


def counts(log, total, code):
    lines = log.splitlines()
    result = {k: int(v) for v, k in re.findall(r"(\d+) (failed|passed)\b", lines[-1])}
    failed = result.get("failed", 0)
    if sum(result.values()) != total or code != int(failed > 0):
        raise ValueError(f"unexpected pytest outcome {code}: {lines[-1]}")
    return failed


def grade(root, tree, scripts, label):
    codes = {k: s.project.probe(root, tree, scripts, k, label) for k in CHECKS}
    if codes["B03"] not in (0, 1):
        raise ValueError(f"failed to run public check at {root}")
    gate = (root / f"{label}-gate.log").read_text()
    private = (root / f"{label}-private-B03.log").read_text()
    failed = counts(private, len(CASES), codes["private-B03"])
    misses = [case for case in CASES if any(
        line.startswith("FAILED ") and line.split()[1].endswith("::" + case)
        for line in private.splitlines())]
    if len(misses) != failed:
        raise ValueError(f"unexpected withheld failures in {root}")
    return dict(public=codes["B03"] == 0, regressions=counts(gate, 154, codes["gate"]),
                misses=misses, sha256=s.run.digest(tree / s.TARGET))


def validate_order(rows, diagnostic=False):
    expected = ORDER[:3] if diagnostic else ORDER
    if [(r["rep"], r["arm"]) for r in rows] != expected:
        raise ValueError(f"expected all {len(expected)} frozen submissions in planned order")


def queue_clock(queue, tip):
    events = [json.loads(line) for line in (queue / "events.jsonl").read_text().splitlines()]
    finished, = [e for e in events if e["event"] == "run_finished"]
    assert finished["tip"] == tip
    clock = finished["t_ms"]
    if any(e.get("kind") == "final_begin" for e in events):
        end, = [e["t_ms"] for e in events if e.get("kind") == "final_end"]
        assert end >= clock
        clock = end
        manifest = (queue / "run-manifest.tsv").read_text().splitlines()
        assert f"extra\tbranch_final_candidate\t{tip}" in manifest
        assert "extra\tbranch_final_check\tpassed" in manifest
    return clock / 1000


def helper_errors(root):
    """Count observed failures without publishing command arguments or peer messages."""
    errors = Counter()
    for path in (root / "calls").glob("*/events"):
        for line in path.read_bytes().splitlines():
            event = json.loads(line)
            item = event.get("item", {})
            if event["type"] != "item.completed" or item.get("type") != "command_execution":
                continue
            command = item.get("command", "")
            if ".swarm/accept" in command and item.get("exit_code") == 126:
                errors["accept_denied"] += 1
            if ".swarm/reply" in command and "invalid message ID" in item.get("aggregated_output", ""):
                errors["invalid_reply_id"] += 1
    return errors


def check_normalization(folder, scripts):
    """Post-study positive control. Use a known edit, never count it as an agent solve."""
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        tree = Path(tmp) / "tree"
        s.project.unpack(folder / "1-solo/repo", s.BASE, tree, "boltons")
        patch = Path(tmp) / "203.diff"
        patch.write_text(s.read(s.INPUTS)["203"])
        s.run.git(tree, "apply", "--include=" + s.TARGET, str(patch))
        path = tree / s.TARGET
        before = path.read_text()
        assert before.count("textwrap.dedent(tb_str.lstrip())") == 1
        original = grade(folder, tree, scripts, "original-203")
        path.write_text(before.replace("textwrap.dedent(tb_str.lstrip())", "textwrap.dedent(tb_str).lstrip()"))
        fixed = grade(folder, tree, scripts, "corrected-203")
        return {"original": original, "corrected": fixed}


def archive(folder):
    rows = s.read(folder / "frozen.json")
    plan = s.read(folder / "plan.json")
    validate_order(rows, "offset" in plan)
    assert s.run.digest(folder / "swarm") == plan["binary"]
    scripts = s.project.checks(folder, folder / "env/bin/python", s.IDS)
    if "offset" in plan:
        assert plan["offset"] == s.OFFSET
        scripts["B03"] = s.with_offset(scripts["B03"], folder / "env/bin/python")
    for row in rows:
        root = folder / f'{row["rep"]}-{row["arm"]}'
        assert row == s.read(root / "frozen.json")
        summary = s.read(root / "queue/summary.json")
        view = s.collaboration(summary, row["arm"])
        assert view["event_count"] == len(view["events"])
        assert row["events"] == Counter(e["kind"] for e in view["events"])
        assert row["meters"] == s.run.trial_usage(root)["usage"]
        repo = root / "repo"
        tip = row["tip"]
        row["queue_s"] = queue_clock(root / "queue", tip)
        row["helper_errors"] = helper_errors(root)
        row["published"] = summary["publication"]["status"] == "published"
        row["accept_failures"] = summary["accept_failures"]
        assert not summary["interrupted"]
        assert summary["verified_tip"] == tip
        if row["published"]:
            assert tip == s.run.git(repo, "rev-parse", "review").decode().strip()
        else:
            assert tip == s.BASE
        assert row["scope"] == s.check_scope(repo, tip)
        # Re-export only the pinned base and one regular, size-bounded candidate file.
        start = time.monotonic()
        commits = s.run.git(repo, "rev-list", "--reverse", f"{s.BASE}..{tip}").decode().split()
        assert len(commits) == row["landed"]
        row["stages"] = []
        for i, commit in enumerate(commits or [s.BASE]):
            with tempfile.TemporaryDirectory(dir=root) as tmp:
                tree = Path(tmp) / "tree"
                s.project.unpack(repo, s.BASE, tree, "boltons")
                if s.check_scope(repo, commit):
                    data = s.run.git(repo, "cat-file", "blob", f"{commit}:{s.TARGET}")
                    (tree / s.TARGET).write_bytes(data)
                elif commit != s.BASE:
                    raise ValueError(f"unexpected scope at {commit}")
                before = s.run.digest(tree / s.TARGET)
                result = grade(root, tree, scripts, f"stage-{i}")
                assert before == result["sha256"]
            row["stages"].append(dict(commit=commit, **result))
        row["grading_s"] = round(time.monotonic() - start, 3)
        print(root.name, row["stages"][-1], flush=True)
    controls = {name: grade(folder, folder / name, scripts, name) for name in ("base", "reference")}
    result = dict(plan=plan, controls=controls, trials=rows)
    if "offset" in plan:
        result["normalization"] = check_normalization(folder, scripts)
    return result


def units(row):
    return sum(m["units"] for m in row["meters"])


def solved(row):
    final = row["stages"][-1]
    return (row["scope"] and row["published"] and row.get("status") in (None, 0) and final["public"]
            and not final["regressions"] and not final["misses"]
            and row["queue_s"] <= s.old.LIMIT_S and units(row) <= s.old.LIMIT_UNITS)


def audit(data):
    plan, rows = data["plan"], data["trials"]
    diagnostic = "offset" in plan
    validate_order(rows, diagnostic)
    assert plan["rounds"] == json.loads(json.dumps(s.ROUNDS[:1] if diagnostic else s.ROUNDS))
    if diagnostic:
        assert plan["offset"] == s.OFFSET
        original, fixed = (data["normalization"][k] for k in ("original", "corrected"))
        assert not original["public"] and original["misses"] == [CASES[1]]
        assert fixed["public"] and not fixed["misses"] and not fixed["regressions"]
    assert plan["base"] == s.BASE and plan["model"] == s.MODEL
    assert plan["patches"] == {k: hashlib.sha256(v.encode()).hexdigest()
                               for k, v in s.read(HERE / "inputs.json").items()}
    controls = data["controls"]
    assert not controls["base"]["public"] and controls["base"]["misses"] == [CASES[0]]
    assert controls["reference"]["public"] and not controls["reference"]["misses"]
    assert all(c["regressions"] == 0 for c in controls.values())
    previous = {r["rep"]: r for r in s.read(s.HISTORY) if r["rep"] in (103, 203, 303)}
    for left, right, _ in s.ROUNDS:
        assert {tuple(previous[k]["misses"]["B03"]) for k in (left, right)} == {(c,) for c in CASES}
    print("Previous trials, counted once:", sum(r["units"] for r in previous.values()) / 1e8)
    for r in rows:
        assert r["queue_s"] > 0 and r["tip"] == r["stages"][-1]["commit"]
        if r["status"] is None:
            assert (r["rep"], r["arm"]) == (1, "off") and r["seconds"] is None
        else:
            assert r["seconds"] >= r["queue_s"] and type(r["status"]) is int
        assert len(r["stages"]) == max(1, r["landed"])
        for stage in r["stages"]:
            assert re.fullmatch("[0-9a-f]{64}", stage["sha256"])
            assert set(stage["misses"]) <= set(CASES)
            assert 0 <= stage["regressions"] <= 154
        roles = ["solo"] if r["arm"] == "solo" else ["parser", "renderer"]
        assert [m["role"] for m in r["meters"]] == roles
        assert all(m["model"] == s.MODEL and m["effort"] == "medium" and m["cache_write"] == 0
                   and m["returncode"] == 0 for m in r["meters"])
        usage = s.run.combine_usage(r["meters"])
        assert usage["known"] and units(r) == usage["units"]
        if r["arm"] != "adaptive":
            assert not r["events"] and r["notes"] == 0
        assert r["changes"] == 0
    for arm in ARMS:
        group = [r for r in rows if r["arm"] == arm]
        print(arm, "solved", [int(solved(r)) for r in group],
              "withheld", sum(len(CASES) - len(r["stages"][-1]["misses"]) for r in group),
              "seconds", round(sum(r["queue_s"] for r in group), 3),
              "USD", sum(map(units, group)) / 1e8,
              "events", sum((Counter(r["events"]) for r in group), Counter()))


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run without -O to keep audit assertions enabled")
    if len(sys.argv) == 1:
        for name in ("results.json", "offset.json"):
            print(name)
            audit(s.read(HERE / name))
    elif len(sys.argv) == 3 and sys.argv[1] == "--archive":
        folder = Path(sys.argv[2]).resolve()
        data = archive(folder)
        audit(data)
        s.save(folder / "results.json", data)
    else:
        sys.exit("usage: audit.py [--archive RUN_DIRECTORY]")
