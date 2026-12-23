"""Check a frozen S2 source export for the three observed defects. Never used for scoring."""
import argparse
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from cases import CASES, DAG, RUN
from probes import script
from run import WRAPPER

CHECKS = r'''let mut failed = false;
for (name, input, want) in [
    ("quoted-spaces", r#"[" job ", tail]"#, vec![" job ", "tail"]),
    ("literal-brackets", "[job], tail", vec!["[job]", "tail"]),
    ("empty-quotes", r#"head, '', "", tail"#, vec!["head", "tail"]),
] {
    let text = format!("---\ndepends_on: {input}\nallow_test_changes: {input}\n---\nbody");
    let (m, _) = parse_task_frontmatter(&text);
    if m.depends_on != want || m.allow_test_changes != want {
        eprintln!("mismatch {name}");
        failed = true;
    }
}
if failed { std::process::exit(1); }'''


def check(source):
    root = source.resolve()
    for name in (DAG, RUN):
        path = root / name
        if (path.resolve() != path or not path.is_file() or path.stat().st_nlink != 1
                or path.stat().st_size > 1024 * 1024):
            raise ValueError(f"expected a regular exported module at {path}")
    with tempfile.TemporaryDirectory() as work:
        probe = Path(work) / "check.sh"
        body = script("S2", "example").replace(CASES["S2"].visible, CHECKS)
        if CHECKS not in body:
            raise RuntimeError("could not insert parser regressions into the S2 probe")
        # Only a completed, failing assertion is a semantic mismatch.
        probe.write_text(body.replace('"$d/test" --quiet || exit 1', '"$d/test" --quiet || exit 23'))
        result = subprocess.run(["sh", WRAPPER, "sh", probe], cwd=root, timeout=60,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    failures = [s.removeprefix("mismatch ") for s in result.stdout.splitlines()
                if s.startswith("mismatch ")]
    if result.returncode != (23 if failures else 0):
        raise RuntimeError(f"could not run parser checks in {root}: {result.stdout[:500]}")
    return failures


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path, help="frozen Rust source export, e.g. S2-scoped/grade")
    args = parser.parse_args()
    try:
        errors = check(args.source)
    except (ValueError, OSError, RuntimeError, subprocess.TimeoutExpired) as exc:
        parser.error(str(exc))
    for error in errors:
        print(f"parser mismatch in {error}")
    sys.exit(int(bool(errors)))
