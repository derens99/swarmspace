"""Post-hoc differential probes. Neither these probes nor the reference is shown to workers."""
import json
import os
from pathlib import Path
import subprocess
import sys


def exercise(key):
    out = {}

    def check(label, fn):
        try:
            out[label] = fn()
        except Exception as err:
            out[label] = type(err).__name__

    if key == "B01":
        from itertools import islice
        from boltons.iterutils import backoff_iter
        for start, stop in [(0, 4), (1.5, 1.5), (1.5, 3), (2, 8)]:
            for count in (0, 1, 3, None):
                for factor in (1., 1.5, 2.):
                    check(str((start, stop, count, factor)),
                          lambda: list(islice(backoff_iter(start, stop, count, factor), 10)))
    elif key == "B02":
        from boltons.strutils import pluralize
        for word in ("ox", "oxen", "Box", "TAX", "flux", "fox", "mix", "apex", "axis",
                     "fax", "x", "xylophone", "boxes", "species", "cherry", "research"):
            check(word, lambda: pluralize(word))
    elif key == "B03":
        from boltons.tbutils import ParsedException
        for indent in (0, 1, 4, 9):
            for offset in (0, 1, 5):
                for symbol in ("^", "~~^^", None):
                    lines = ["Traceback (most recent call last):",
                             '  File "foo.py", line 4, in add', "    answer = a + b"]
                    if symbol:
                        lines.append(" " * (offset + 4) + symbol)
                    lines.append("ValueError: fail")
                    sample = "\n".join(" " * indent + line for line in lines)
                    def trace():
                        tb = ParsedException.from_string(sample)
                        return [tb.frames, tb.to_string()]
                    check(str((indent, offset, symbol)), trace)
    elif key == "B04":
        from random import Random
        from boltons.statsutils import Stats
        random = Random(79)
        for _ in range(128):
            values = [random.randrange(20) for _ in range(10)]
            for precision in (0, 2):
                stats = Stats(values)
                stats._pearson_precision = precision
                check(str((values, precision)), lambda: stats.pearson_type)
    elif key == "B05":
        from datetime import datetime, timedelta, timezone
        from boltons.timeutils import Eastern, Pacific
        for zone in (Eastern, Pacific):
            for year, month, day in ((2023, 11, 5), (2024, 11, 3), (2024, 3, 10), (2025, 3, 9)):
                for half in range(8):
                    delta = timedelta(minutes=half * 30)
                    for fold in (0, 1):
                        dt = (datetime(year, month, day, tzinfo=zone) + delta).replace(fold=fold)
                        check(str((zone, year, month, day, half, fold)),
                              lambda: [str(dt.utcoffset()), str(dt.dst()), dt.tzname()])
                for hour in range(4, 13):
                    utc = datetime(year, month, day, hour, 30, tzinfo=timezone.utc)
                    def convert():
                        result = utc.astimezone(zone)
                        return [result.isoformat(), result.fold, result.tzname()]
                    check(str((zone, utc)), convert)
    assert out
    return out


def main(folder, interpreter, dest):
    from race import run
    data = {}
    for row in json.loads((folder / "rows.json").read_text()):
        key = row["pair"]
        paths = {"reference": folder / "control" / key / "reference",
                 row["arm"] + str(row["rep"]): Path(row["root"]) / "grade"}
        for name, path in paths.items():
            if name in data.setdefault(key, {}):
                continue
            args = ["sh", str(run.WRAPPER), "uv", "run", "--offline", "--no-project",
                    "--python", interpreter, "python", "-B", str(Path(__file__).resolve()), key]
            raw = subprocess.check_output(args, cwd=path, env=dict(os.environ, PYTHONPATH=str(path)),
                                          timeout=15)
            data[key][name] = json.loads(raw)
    summary = {}
    for key, outcomes in data.items():
        reference = outcomes.pop("reference")
        summary[key] = dict(cases=len(reference), differences={})
        for arm, results in outcomes.items():
            assert results.keys() == reference.keys()
            diff = [k for k in reference if reference[k] != results[k]]
            print(key, arm, len(diff), "of", len(results), diff[:1])
            summary[key]["differences"][arm] = dict(count=len(diff), first=[
                dict(input=k, expected=reference[k], actual=results[k]) for k in diff[:2]])
    Path(dest).write_text(json.dumps(summary, indent=2) + "\n")


if __name__ == "__main__":
    if len(sys.argv) == 2:
        print(json.dumps(exercise(sys.argv[1])))
    else:
        main(Path(sys.argv[1]).resolve(), sys.argv[2], sys.argv[3])
