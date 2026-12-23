"""Offline source localization. Reads pinned public bases, never a submitted patch."""
from collections import Counter
from io import BytesIO
import json
from math import log
from pathlib import Path
import re
import sys
import tarfile
import time

from suite_replay import BACKLOG, project, transfer, run


def tokens(text):
    return [x.lower() for x in re.findall(r"[A-Za-z_][A-Za-z0-9_]{2,}", text)]


def sources(source, rev, package):
    archive = run.git(source, "archive", rev, package)
    with tarfile.open(fileobj=BytesIO(archive)) as tar:
        for entry in tar:
            if entry.isfile() and entry.name.endswith((".py", ".pyi")):
                yield entry.name, tar.extractfile(entry).read().decode()


def rankings(files, requests):
    docs = {p: Counter(tokens(body)) for p, body in files.items()}
    total = len(docs)
    mean_length = sum(c.total() for c in docs.values()) / total
    df = Counter(t for counts in docs.values() for t in counts)
    # Index public definitions and module paths separately from implementation.
    defs = {p: set(tokens(" ".join(re.findall(
        r"(?m)^\s*(?:async\s+)?(?:class|def)\s+(\w+)", body)))) for p, body in files.items()}
    paths = {p: set(tokens(p)) for p in files}
    fields = {p: defs[p] | paths[p] for p in files}
    field_df = Counter(t for terms in fields.values() for t in terms)

    for issue, (description, example) in requests.items():
        terms = set(tokens(description+"\n"+example))
        baseline, structured = {}, {}
        for p, doc in docs.items():
            norm = 1.2 * (0.25 + 0.75 * doc.total() / mean_length)
            baseline[p] = sum(log((total + 1)/(df[t] + 0.5)) * doc[t] * 2.2 / (doc[t]+norm)
                              for t in sorted(terms) if t in doc)
            bonus = sum(log((total+1)/(field_df[t]+0.5))
                        for t in sorted(terms & fields[p]))
            structured[p] = baseline[p] + 4 * bonus
        yield issue, [sorted(files, key=lambda p: (-scores[p], p))[:3]
                      for scores in (baseline, structured)]


def evaluate(boltons, faker, output):
    result = {}
    for m, source, package, oracle in ((project, boltons, "boltons", BACKLOG),
                                       (transfer, faker, "faker", BACKLOG/"faker")):
        start = time.monotonic()
        files = dict(sources(source, m.BASE, package))
        queries = {m.key(i):m.PUBLIC[i] for ids in m.BATCHES.values() for i in ids}
        predictions = dict(rankings(files, queries))
        elapsed = round(time.monotonic()-start, 3)
        # No per-issue paths, allowlist, oracle tests, or diffs during retrieval.
        controls = json.loads((oracle/"controls.json").read_text())
        data = {key:dict(bm25=top[0], structured=top[1], actual=controls[key]["paths"])
                for key, top in predictions.items()}
        result[package] = dict(base=m.BASE, files=len(files), seconds=elapsed, rows=data)
        for method in ("bm25","structured"):
            exact = [k for k, v in data.items() if v[method][:1] == v["actual"]]
            all3 = [k for k, v in data.items() if set(v["actual"]) <= set(v[method])]
            print(package, method, len(files), len(exact), len(all3), len(data), elapsed,
                  "missed", sorted(set(data)-set(all3)))
    run.save_json(output, result)


if __name__ == "__main__":
    evaluate(*(Path(arg).absolute() for arg in sys.argv[1:]))
