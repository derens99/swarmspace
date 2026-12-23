"""Replay two shipped features from their common base with live Codex.

Run via uv. With only a destination, validate the checks without calling a
model. Supply a swarm executable as the second argument for the live pair.
For the separate hand-split trial pass the unwrapped executable and "split".
"""
import io
import os
from pathlib import Path
import shlex
import sys
import tarfile

sys.path.insert(0, str(Path(__file__).resolve().parents[3] / "model_matrix"))
import run
from specs import parse_cell

BASE = "1b4377d35e9beaa5d609db075db4f6c59172f5f2"
REFERENCE = "5867801e0882541beb8ba24b7fdf87dfccd96211"
FILES = ("crates/swarm-queue/src/init.rs", "crates/swarm-queue/src/repair_digest.rs")
REQUEST = """Implement two independent changes to the Swarmspace CLI library.
In init.rs add public free_disk_mb: Option<u64> to RepoInitPlan. Use
swarm_workspace::disk::volume_free_bytes(repo) to report whole MiB, None on
error. Include the number or null in to_json, a "Free disk: " line in
render_summary with one decimal GiB or unknown, and a warning below 8 GiB.
In repair_digest.rs extend parse_generic_diagnostics to recognize Swift
failures. For Test Case 'Suite.name' failed (0.0 seconds), ✘ Test name failed
and ◇ Test name failed extract the name into test_or_code. Include lines
starting with Expectation failed: with no name. Use kind failure and keep
the trimmed line as message. Add FailureDigest::to_json(&self) -> String
with summary, truncated and items. Serialize all four FailureItem fields
by their Rust names, use null for absent options and escape strings.
Keep the current tests intact. Use only Rust 1.87 and the existing dependencies."""
IMPORTS = """use swarm_queue::{init::detect_repo_init, json::{parse_json, JsonVal}, repair_digest::*};"""
PUBLIC = r'''let plan = detect_repo_init(std::path::Path::new("."));
assert!(plan.free_disk_mb.is_some());
assert!(plan.render_summary().contains("Free disk: "));
let items = parse_generic_diagnostics("✘ Test example failed");
assert_eq!(items[0].test_or_code.as_deref(), Some("example"));
let d = FailureDigest { summary:"failed".into(), truncated:false, items };
assert!(parse_json(&d.to_json()).unwrap().get("items").is_some());'''
HIDDEN = r'''let mut p = detect_repo_init(std::path::Path::new("."));
assert_eq!(p.free_disk_mb, Some(8191));
assert!(p.warnings.iter().any(|w| w.to_lowercase().contains("disk")));
for (mb, display, json) in [(Some(1536), "1.5 GiB", JsonVal::Num(1536.)), (None, "unknown", JsonVal::Null)] {
    p.free_disk_mb = mb;
    assert!(p.render_summary().lines().any(|s| s == format!("Free disk: {display}")));
    assert_eq!(parse_json(&p.to_json()).unwrap().get("free_disk_mb"), Some(&json));
}
let log = "  Test Case 'A.b' failed (0.0 seconds)\n✘ Test abc() failed\n◇ Test xyz failed\nExpectation failed: \"hi\"\n";
let items = parse_generic_diagnostics(log);
assert_eq!(items.len(), 4);
for ((it, line), name) in items.iter().zip(log.lines()).zip([Some("A.b"),Some("abc()"),Some("xyz"),None]) {
    assert_eq!(it.kind, "failure");
    assert_eq!(it.test_or_code.as_deref(), name);
    assert_eq!(it.message, line.trim());
}
let mut d = FailureDigest { summary:"x\n\"y\\".into(), truncated:true, items };
d.items[0].location = Some("α:\t42".into());
let j = parse_json(&d.to_json()).unwrap();
assert_eq!(j.get("summary").unwrap().as_str(), Some(d.summary.as_str()));
assert_eq!(j.get("truncated"), Some(&JsonVal::Bool(true)));
let arr = j.get("items").unwrap().as_arr().unwrap();
assert_eq!(arr.len(), d.items.len());
for (x, i) in arr.iter().zip(&d.items) {
    assert_eq!(x.get("message").unwrap().as_str(), Some(i.message.as_str()));
    assert_eq!(x.get("kind").unwrap().as_str(), Some("failure"));
    assert_eq!(x.get("test_or_code"), Some(&i.test_or_code.clone().map(JsonVal::Str).unwrap_or(JsonVal::Null)));
    assert_eq!(x.get("location"), Some(&i.location.clone().map(JsonVal::Str).unwrap_or(JsonVal::Null)));
}'''


def make_goal(folder):
    # Each arm gets a separate cold Cargo cache. Only the two requested files
    # vary. Grading exports just their parent, so provide a pinned workspace.
    build = folder / "build"
    build.mkdir()
    data = run.git(run.REPO_ROOT, "archive", BASE, "Cargo.toml", "Cargo.lock",
                   "rust-toolchain.toml", "crates", "README.md", "plugins")
    with tarfile.open(fileobj=io.BytesIO(data)) as archive:
        archive.extractall(build, filter="data")
    tests = build / "crates/swarm-queue/tests"
    tests.mkdir(exist_ok=True)
    for name, body in (("example", PUBLIC), ("hidden", HIDDEN)):
        (tests / f"{name}.rs").write_text(f"{IMPORTS}\n#[test] fn check() {{\n{body}\n}}\n")
    fake = build / "bin"
    fake.mkdir()
    df = fake / "df"
    df.write_text("#!/bin/sh\necho 'Filesystem 1024-blocks Used Available Capacity Mounted on'\n"
                  "echo 'test 16777216 8389632 8387584 51% /'\n")
    df.chmod(0o700)
    setup = f"""#!/bin/sh
set -eu
build={shlex.quote(str(build))}
for f in {' '.join(FILES)}; do
    test -f "$f" && test ! -L "$f" || exit 1
    cp "$f" "$build/$f"
done
case "$PWD" in
    */grade) export CARGO_TARGET_DIR="$build/grade-target" ;;
    *) export CARGO_TARGET_DIR="$build/target" ;;
esac
cd "$build"
"""
    cargo = "cargo test --offline --locked -p swarm-queue "
    # The new APIs are missing at baseline. Cargo returns 101 on compilation
    # or assertion failure. A policy expects 1 for an unmet requirement.
    checks = {"gate": setup + cargo + "--lib -- init::tests repair_digest::tests\n",
              "example": setup + cargo + '--test example || { rc=$?; [ "$rc" = 101 ] && exit 1; exit "$rc"; }\n',
              "hidden": setup + 'export PATH="$build/bin:$PATH"\n' + cargo + "--test hidden\n"}
    return run.Goal("separable", "swarmspace", tuple((p,) for p in FILES), REQUEST, PUBLIC, checks)


def split_runner(harness):
    # Only the file assignments are scripted. Delegate every coding turn to
    # the same frozen adapter, with the same sandbox and usage collection.
    runner = harness / "model_matrix" / "split.py"
    runner.write_text(f'''import subprocess
import sys
from pathlib import Path

prompt = sys.stdin.buffer.read()
if prompt.startswith(b"You are the planner for a swarm"):
    for path in {FILES!r}:
        print(f"=== TASK: {{Path(path).stem.replace('_', '-')}} ===")
        print("Target files:")
        print("- " + path)
else:
    cmd = [sys.executable, "-B", str(Path(__file__).with_name("run.py")), *sys.argv[1:]]
    sys.exit(subprocess.run(cmd, input=prompt).returncode)
''')
    return runner


def main(dest, binary=None, mode="pair"):
    if mode not in ("pair", "split"):
        raise ValueError(f"unknown replay mode {mode}")
    os.umask(0o077)
    folder = Path(dest).resolve()
    folder.mkdir(mode=0o700, parents=True)
    harness, wrapper = run.snapshot_harness(folder)
    if not binary:
        goal = make_goal(folder)
        for rev in (BASE, REFERENCE):
            for f in FILES:
                path = folder / f
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(run.git(run.REPO_ROOT, "show", f"{rev}:{f}"))
            codes = {k: run.run_check(folder, folder, goal, k, rev[:7], wrapper)
                     for k in goal.checks}
            if codes["example"] != (0 if rev == REFERENCE else 1):
                raise RuntimeError(f"invalid policy example exit for {rev}: {codes}")
            checks = {k: code == 0 for k, code in codes.items()}
            print(rev[:7], checks, flush=True)
            if checks != dict(gate=True, example=rev == REFERENCE, hidden=rev == REFERENCE):
                raise RuntimeError("replay checks do not distinguish the shipped changes")
        return
    cell = parse_cell("codex:gpt-6-luna@medium")
    rows = []
    runner = split_runner(harness) if mode == "split" else harness / "model_matrix/run.py"
    for arm in (("team",) if mode == "split" else ("solo", "team")):
        work = folder / arm
        work.mkdir()
        goal = make_goal(work)
        rows.append(run.run_autonomy_trial(
            folder, cell, "R1", 1, arm, goal, run.REPO_ROOT, BASE, Path(binary).resolve(),
            runner, wrapper, os.environ["CODEX_APP_RUNTIME_CLI_PATH"],
            {}, recommended_tier="medium", dry_run=False, rehearse=None,
            mutation_budget=8, mutation_min_kill=80, skip_mutation=True))
        run.save_json(folder / "rows.json", rows)


if __name__ == "__main__":
    main(*sys.argv[1:])
