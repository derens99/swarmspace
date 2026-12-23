"""Paired four-session comparison across the entire pinned Boltons suite."""
from itertools import product
import json
import os
from pathlib import Path
import shlex
import sys

import luna_challenge as pilot
from luna_challenge import BASE, MODEL, PATHS, old, project, read, run, save

PROBE = Path(__file__).with_name("boltons_probe.py").resolve()
DOMAINS = {
    **pilot.DOMAINS,
    1: ([6, 8, 8, 1, 1], "start minus one, delta to stop, count (0 inferred, else count minus one used), list wrapper flag, growing factor flag."),
    2: ([7, 2, 4], "word (box, fox, tax, wax, ox, child, cat, bus), capitalization (lower/title/upper), count."),
    4: ([12, 64, 4], "skewness code (subtract 6 then divide by 4), kurtosis code (divide by 8 then add 2), decimal precision minus one."),
    6: ([5, 4, 1, 1], "columns, headers (None/empty/numeric/full/short), show headers, shorten last row flag."),
    7: ([12, 12, 7, 1], "start and end (each subtract 6 then halve), step index into [-2,-.5,-.1,0,.1,.25,1,2], lazy flag."),
    8: ([32, 6], "bit width minus one, integer relative to limit (-1/zero/half/last fitting/limit/limit+1/twice limit)."),
    9: ([31, 31, 3], "left and right excluded bit masks, relation (<, <=, >, >=)."),
    10: ([12, 7, 7, 5], "list length, start and end indices into [None,-99,-5,-1,0,1,5,99], stride index into [None,-3,-1,0,1,2]."),
    11: ([2, 6, 6, 2], "encoding (latin1/utf8/cp1252), key and value indices (umlaut/space/plus/ampersand/accents/sharp s/y umlaut), extra pair copies."),
    12: ([1, 10, 2, 1], "module (dictutils/urlutils), item count, source (iterator/generator/list), preexisting items flag."),
    13: ([1, 2, 5], "factory (tuple/list), empty name (none/type/field), field position."),
    14: ([55], "GUID size, including both valid endpoints and invalid sizes."),
    15: ([14, 31, 32], "width minus one, value before truncation to width, index plus 16."),
    16: ([12, 12, 1, 1], "first and second lengths, tuple elements flag, one-shot input flag."),
    17: ([9, 1, 12], "level plus four, outliers flag, number of repeated values above 20."),
    19: ([3, 1, 1], "exception (key/runtime/value/type), active handler at construction flag, extra message flag."),
    20: ([2, 4, 6, 1], "suffix (absent/log/txt), retention minus one, rotations minus one, pathlib flag."),
}
IDS = sorted(DOMAINS)
ORDER = [(i, arm) for i in IDS for arm in
         (("ordinary", "challenge") if i % 2 else ("challenge", "ordinary"))]


def qualify(folder, controls):
    """Check generated families against the base and reference before dispatch."""
    root = folder / "qualification"
    root.mkdir(exist_ok=True)
    record = {}
    for i in IDS:
        key = project.key(i)
        bounds = DOMAINS[i][0]
        # Use all values on small axes and a deterministic spread on large ones.
        axes = [sorted({0, n, n//2, min(1,n), max(0,n-1)}) if n > 14 else range(n+1)
                for n in bounds]
        inputs = list(product(*axes))
        if len(inputs) > 5000:
            inputs = inputs[::len(inputs)//5000+1]
        command = generated_script(folder, i, inputs)
        results = {}
        for name in ("base", "reference"):
            code = project.probe(root, controls/name, {"generated": command}, "generated", name+key)
            if code:
                raise ValueError((key, name, code))
            lines = (root / f"{name}{key}-generated.log").read_text().splitlines()
            rows = [json.loads(line) for line in lines]
            assert [tuple(r[0]) for r in rows] == inputs
            failed = [r for r in rows if r[1] != r[2]]
            results[name] = len(failed)
            print(key, name, len(failed), "/", len(inputs), str(failed[:1])[:145], flush=True)
        record[key] = dict(inputs=len(inputs), failures=results)
    if any(not r["failures"]["base"] for r in record.values()):
        raise ValueError("a generated family did not distinguish the base")
    if {k for k, r in record.items() if r["failures"]["reference"]} != {"B03", "B06"}:
        raise ValueError("inspect reference failures")
    save(folder/"qualification.json", record)


def generated_script(folder, i, cases):
    cmd = project.command(folder/"env/bin/python", str(PROBE), str(i)).rstrip()
    err = shlex.quote(str(folder / "adapter.err"))
    return f"{cmd} 2>{err} <<'CASES'\n" + json.dumps(cases) + "\nCASES\n"


def plan(folder, controls):
    files = [Path(__file__), pilot.SCRIPT, PROBE, pilot.PROBE, run.WRAPPER, Path(run.__file__),
             Path(project.__file__), pilot.SCRIPT.with_name("collective.py"),
             pilot.SCRIPT.with_name("synthesis.py")]
    checks = {str(p.relative_to(controls)):run.digest(p)
              for name in ("grader", "original")
              for p in (controls/name/"tests").glob("test_*.py")
              if any(p.name == Path(node.split("::")[0]).name for i in IDS
                     for node in project.PROFILE["tasks"][i-1]["cases"])}
    return dict(base=BASE, model=MODEL, effort="medium", order=ORDER, calls=4,
                limits=[old.LIMIT_S, old.LIMIT_UNITS], binary=run.digest(folder / "swarm"),
                harness={p.name:run.digest(p) for p in files}, tests=checks,
                domains=DOMAINS, paths=PATHS, requests=project.PUBLIC,
                scoring="Existing gate plus public example plus complete withheld group within budget. "
                        "Missing results count as unsolved. Report 17 new tasks separately.")


def main(folder, source, controls):
    folder = run.ensure_private_folder(folder)
    os.environ["UV_CACHE_DIR"] = str(folder / "cache")
    scripts = project.checks(controls, folder / "env/bin/python", IDS)
    run.check_frozen_plan(folder, plan(folder, controls))
    if not (folder / "qualification.json").exists():
        qualify(folder, controls)
    rows = []
    for i, arm in ORDER:
        root = folder / f"{project.key(i)}-{arm}"
        if (root / "interrupted.json").exists():
            row = read(root / "interrupted.json")
        else:
            try:
                row = pilot.trial(folder, source, i, arm, scripts, domains=DOMAINS, probe=PROBE)
            except RuntimeError:
                row = read(root / "interrupted.json")
                print(root.name, "incomplete", row["status"], flush=True)
        rows.append(row)
        save(folder / "progress.json", rows)
        if len(rows) >= 2 and all("summary" not in r for r in rows[-2:]):
            raise RuntimeError("two consecutive incomplete runs, inspect runner logs")
    save(folder / "frozen.json", rows)


if __name__ == "__main__":
    os.umask(0o077)
    main(*(Path(p).resolve() for p in sys.argv[1:]))
