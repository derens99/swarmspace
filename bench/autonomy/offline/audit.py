"""Recheck frozen candidates after the live runs. No model calls or retry feedback."""
import argparse
from collections import Counter
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tarfile
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from cases import CASES, REVS, SWARM, SWIFT_APP, PKG
from run import ORDER, WRAPPER, git, digest
from worker import records, save, usage

PACKAGE = """// swift-tools-version: 6.0
import PackageDescription
let package = Package(
    name: "SampleApp",
    platforms: [.macOS(.v14)],
    targets: [
        .target(name: "FootballDomain"),
        .testTarget(name: "FootballDomainTests", dependencies: ["FootballDomain"]),
    ])
"""


def extract(repo, base, dest, swift):
    paths = [PKG+"Sources/FootballDomain", PKG+"Tests/FootballDomainTests"] if swift else []
    data = git(repo, "archive", "--format=tar", base, "--", *paths)
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        for member in archive:
            if member.isfile():
                archive.extract(member, dest, filter="data")
            elif not member.isdir():
                raise ValueError(f"unexpected file type in {member.name}")
    if swift:
        (dest/PKG/"Package.swift").write_text(PACKAGE)


def test_names(log, swift):
    if swift:
        return Counter(re.findall(r"Test (?!run with \d+ tests?\b)(.+?) passed after ", log))
    return Counter(re.findall(r"^test (\S+) \.\.\. ok$", log, re.M))


def suite(dest, label, swift, logdir):
    home = logdir/label
    home.mkdir()
    env = dict(os.environ, SWARM_HOME=str(home), CARGO_NET_OFFLINE="true",
               CARGO_TARGET_DIR=str(logdir/"target"), SWIFT_MODULECACHE_PATH=str(logdir/"swift-cache"))
    if swift:
        cmd = ["xcrun","swift","test","--disable-sandbox","--cache-path",str(logdir/"packages"),
               "--config-path",str(logdir/"config"),"--security-path",str(logdir/"security")]
        working = dest/PKG
    else:
        cmd = ["cargo","test","--locked","--offline","-p","swarm-queue","--lib"]
        working = dest
    result = subprocess.run(["sh",WRAPPER,*cmd],cwd=working,env=env,stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT,text=True,timeout=300)
    (home/"suite.log").write_text(result.stdout)
    names = test_names(result.stdout, swift)
    return result.returncode == 0 and bool(names), names


def verify(root, row, case):
    base, tip = REVS[case.repo], row["tip"]
    if base!=row["base"] or not re.fullmatch("[a-f0-9]{40}",tip):
        raise ValueError(f"bad revisions in {root}")
    for k,v in usage(root).items():
        if v!=row[k]:
            raise ValueError(f"usage mismatch for {k} in {root}")
    repo = root/"repo"
    changed = git(repo,"diff","--no-renames","--name-only","-z",base,tip).decode().split("\0")[:-1]
    if not row["scope"] or not set(changed).issubset(case.files) or len(changed)!=row["changed"]:
        raise ValueError(f"out of scope in {root}")
    if git(repo,"diff",base,tip)!=(root/"submission.diff").read_bytes():
        raise ValueError(f"candidate mismatch in {root}")
    return changed


def audit(folder, output):
    if (folder/"comparison.json").is_file():
        from experiments.compare import ORDER as expected_order
        path = folder/"comparison.json"
    else:
        expected_order = ORDER
        path = folder/"rows.json"
    rows = json.loads(path.read_text())
    if [(r["pair"], r["arm"]) for r in rows]!=expected_order:
        raise ValueError("need a complete trial including all failed attempts")
    if any(row["repo"] != CASES[row["pair"]].repo for row in rows):
        raise ValueError("trial repository mismatch")
    evidence = []
    output.mkdir()
    for repo_name, prefix in [(SWARM,"S"),(SWIFT_APP,"P")]:
        swift = repo_name==SWIFT_APP
        base = REVS[repo_name]
        with tempfile.TemporaryDirectory(dir=output) as tmp:
            dest = Path(tmp)
            first = next(row for row in rows if row["repo"] == repo_name)
            source = folder/(first["pair"]+"-"+first["arm"])/"repo"
            extract(source, base, dest, swift)
            ok, expected = suite(dest, prefix+"-base", swift, output)
            if not ok:
                raise RuntimeError(f"baseline failed, see {output}/{prefix}-base/suite.log")
            print(repo_name, "baseline", expected.total(), flush=True)
            allowed = {name for case in CASES.values() if case.repo==repo_name for name in case.files}
            original = {name: (dest/name).read_bytes() for name in allowed}
            for row in rows:
                if row["repo"]!=repo_name:
                    continue
                key = row["pair"]
                label = key+"-"+row["arm"]
                root = folder/label
                changed = verify(root,row,CASES[key])
                for name, data in original.items():
                    if name in changed:
                        data = git(root/"repo","show",row["tip"]+":"+name)
                    path = dest/name
                    if path.resolve()!=path or not path.is_file() or path.stat().st_nlink!=1:
                        raise ValueError(f"unexpected audit file {path}")
                    if path.read_bytes()!=data:
                        path.write_bytes(data)
                ok, found = suite(dest,label,swift,output)
                lost = (expected-found).total()
                proof = dict(pair=key,arm=row["arm"],base_tests=expected.total(),
                             passing=found.total(),missing=lost,suite_passed=ok and not lost,
                             patch_sha256=digest(root/"submission.diff"),calls=records(root))
                evidence.append(proof)
                save(output/"audit.json",evidence)
                print(label, "passed" if proof["suite_passed"] else "FAILED",found.total(),lost,flush=True)


if __name__=="__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("live",type=Path)
    parser.add_argument("new_output",type=Path)
    args = parser.parse_args()
    audit(args.live.resolve(),args.new_output.resolve())
