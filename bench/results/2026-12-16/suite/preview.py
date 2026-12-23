"""Score the read-only Rust CLI on full checkouts. No coding sessions."""
from pathlib import Path
import json
import os
import subprocess
import sys
import time

from suite_replay import BACKLOG, run, project, transfer


def score(folder, binary, boltons, faker):
    os.umask(0o077)
    folder = run.ensure_private_folder(folder)
    folder.mkdir(mode=0o700)
    output = {"binary": run.digest(binary)}
    for m, source, package, oracle in [(project, boltons, "boltons", BACKLOG),
                                       (transfer, faker, "faker", BACKLOG/"faker")]:
        repo = folder / package
        run.checkout(source, repo, m.BASE)
        checks = [dict(name=m.key(i), example=" ".join(" ".join(m.PUBLIC[i]).splitlines()), preserve=False)
                  for ids in m.BATCHES.values() for i in ids]
        policy = folder / (package+".json")
        run.save_json(policy, dict(repository=str(repo), suite="exit 2", checks=checks))
        start = time.monotonic()
        data = json.loads(subprocess.check_output([str(binary), "goal", "Project maintenance", str(repo),
                                                  "--suggest-paths", "--json", "--policy", str(policy)],
                                                 env=dict(os.environ, SWARM_HOME=str(folder/"home"))))
        assert not (folder/"home/goals").exists()
        data["seconds"] = round(time.monotonic()-start, 3)
        actual = json.loads((oracle/"controls.json").read_text())
        rows = data["results"]
        assert [r["name"] for r in rows] == [c["name"] for c in checks]
        for r in rows:
            r["expected"] = actual[r["name"]]["paths"]
        data["exact_first"] = sum(r["expected"] == r["suggestions"][:1] for r in rows)
        data["covered"] = sum(set(r["expected"]) <= set(r["suggestions"]) for r in rows)
        print(package, data["searched"],data["skipped"],data["exact_first"],data["covered"],len(rows),data["seconds"])
        output[package] = data
    run.save_json(folder/"preview.json",output)


if __name__ == "__main__":
    score(*(Path(arg).absolute() for arg in sys.argv[1:]))
