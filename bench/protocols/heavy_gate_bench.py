#!/usr/bin/env python3
"""Heavy-gate benchmark: how much does `swarm run` save when the gate is slow?

Generates an offline, std-only Cargo workspace and eight tasks, replays them
with a deterministic mock runner, and compares integration arms. Every
published branch is then checked with the full `cargo test --workspace`.

  python3 bench/protocols/heavy_gate_bench.py \\
      --work /tmp/heavy --out /tmp/heavy-results --swarm target/release/swarm

Needs Python 3.8+, git and cargo. No network, no agents, no third-party code.
"""
import argparse
import json
import os
import pathlib
import shutil
import statistics
import subprocess
import sys
import time

FEATURES = ["alpha", "beta", "gamma", "delta", "epsilon", "zeta"]
TEST = "cargo test --offline --workspace"
ARMS = {
    "cold-serial": ["--cold-gate"],
    "warm-land": ["--land", "--warm-workers"],
    "warm-lanes-affected": [
        "--land", "--warm-workers", "--gate-lanes", "4", "--affected-tests",
    ],
    # `--gate-cache --gate-cache-dir <dir>` is appended at run time.
    "warm-lanes-affected-cache": [
        "--land", "--warm-workers", "--gate-lanes", "4", "--affected-tests",
    ],
}
CACHE_ARM = "warm-lanes-affected-cache"
BASELINE = "cold-serial"
MARKER = ".heavy-gate-bench"
GIT = ["git", "-c", "user.name=Swarmspace", "-c", "user.email=swarmspace@localhost",
       "-c", "commit.gpgsign=false", "-c", "core.hooksPath=/dev/null"]
COLUMNS = ["arm", "rep", "pass", "status", "wall_s", "median_gate_s", "gate_runs",
           "narrowed_gates", "cache_hits", "landed", "tasks", "full_suite", "verify_s"]


def clean_env():
    """The environment for every cargo and swarm process.

    A shared target directory or compiler cache would hide the cold/warm
    difference being measured, so both are removed.
    """
    env = dict(os.environ)
    for key in ("CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR", "RUSTC_WRAPPER",
                "CARGO_BUILD_RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER"):
        env.pop(key, None)
    env["CARGO_NET_OFFLINE"] = "true"
    env["CARGO_TERM_COLOR"] = "never"
    return env


def run(command, cwd, check=True, timeout=None):
    done = subprocess.run(command, cwd=cwd, env=clean_env(), capture_output=True,
                          text=True, timeout=timeout)
    if check and done.returncode:
        sys.exit(f"{' '.join(map(str, command))} failed in {cwd}:\n{done.stdout}{done.stderr}")
    return done


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


# --------------------------------------------------------------------------
# Fixture workspace
# --------------------------------------------------------------------------

CORE_LIB = """//! Shared numeric helpers used by every feature crate.

/// A value the generic helpers can fold over.
pub trait Numeric: Copy + Default + PartialOrd + std::fmt::Debug {
    fn from_u64(value: u64) -> Self;
    fn add(self, other: Self) -> Self;
}

macro_rules! numeric {
    ($($t:ty),*) => {$(
        impl Numeric for $t {
            fn from_u64(value: u64) -> Self { value as $t }
            fn add(self, other: Self) -> Self { self + other }
        }
    )*};
}
numeric!(u32, u64, u128, i64, i128, f32, f64);

pub fn sum<T: Numeric>(values: &[T]) -> T {
    values.iter().fold(T::default(), |acc, &v| acc.add(v))
}

pub fn series<T: Numeric>(len: u64) -> Vec<T> {
    (1..=len).map(T::from_u64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_a_series() {
        assert_eq!(sum(&series::<u64>(10)), 55);
        assert_eq!(sum(&series::<i128>(4)), 10);
    }
}
"""

MODULE = """//! Generated module {index} of {crate}.
use core_math::{{series, sum, Numeric}};
use std::collections::{{BTreeMap, BTreeSet, HashMap, VecDeque}};

#[derive(Clone, Debug, Default)]
pub struct Window<T: Numeric> {{
    items: VecDeque<T>,
    capacity: usize,
}}

impl<T: Numeric> Window<T> {{
    pub fn new(capacity: usize) -> Self {{
        Self {{ items: VecDeque::new(), capacity }}
    }}

    pub fn push(&mut self, item: T) {{
        self.items.push_back(item);
        while self.items.len() > self.capacity {{
            self.items.pop_front();
        }}
    }}

    pub fn total(&self) -> T {{
        sum(&self.items.iter().copied().collect::<Vec<_>>())
    }}
}}

pub fn fold<T: Numeric>(len: u64, capacity: usize) -> T {{
    let mut window = Window::<T>::new(capacity);
    for item in series::<T>(len) {{
        window.push(item);
    }}
    window.total()
}}

pub fn histogram(len: u64) -> BTreeMap<u64, usize> {{
    let mut counts = HashMap::new();
    for value in 0..len {{
        *counts.entry(value % {modulus}).or_insert(0usize) += 1;
    }}
    counts.into_iter().collect()
}}

pub fn distinct(len: u64) -> BTreeSet<String> {{
    (0..len).map(|v| format!("{{:04}}", v % {modulus})).collect()
}}

#[cfg(test)]
mod tests {{
    use super::*;

    #[test]
    fn windows_agree_across_types() {{
        assert_eq!(fold::<u64>(10, 3), 27);
        assert_eq!(fold::<u32>(10, 3), 27);
        assert_eq!(fold::<u128>(10, 3), 27);
        assert_eq!(fold::<i64>(10, 3), 27);
        assert_eq!(fold::<i128>(10, 3), 27);
        assert!((fold::<f64>(10, 3) - 27.0).abs() < 1e-9);
        assert!((fold::<f32>(10, 3) - 27.0).abs() < 1e-3);
    }}

    #[test]
    fn counts_every_value() {{
        assert_eq!(histogram(100).values().sum::<usize>(), 100);
        assert_eq!(distinct(100).len(), {modulus});
    }}
}}
"""

# A fixed sleep makes the gate's cost the same on fast and slow machines.
WORKLOAD = """
#[cfg(test)]
mod workload {{
    #[test]
    fn fixed_cost_gate() {{
        std::thread::sleep(std::time::Duration::from_millis({ms}));
    }}
}}
"""


def manifest(name, deps):
    lines = "".join(f'{dep} = {{ path = "../{dep}" }}\n' for dep in deps)
    return (f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
            f"\n[dependencies]\n{lines}")


def generate_repo(repo, modules, test_ms):
    if repo.exists():
        if not (repo / MARKER).exists():
            sys.exit(f"{repo} exists and was not created by this harness; not removing it")
        shutil.rmtree(repo)
    crates = ["core_math", *(f"mod_{f}" for f in FEATURES), "app_cli"]
    members = ", ".join(f'"crates/{c}"' for c in crates)
    write(repo / "Cargo.toml", f'[workspace]\nresolver = "2"\nmembers = [{members}]\n')
    write(repo / ".gitignore", "target/\n")
    write(repo / MARKER, "generated by bench/protocols/heavy_gate_bench.py\n")
    workload = WORKLOAD.format(ms=test_ms)

    core = repo / "crates/core_math"
    write(core / "Cargo.toml", manifest("core_math", []))
    write(core / "src/lib.rs", CORE_LIB + workload)

    for number, feature in enumerate(FEATURES):
        name = f"mod_{feature}"
        root = repo / "crates" / name
        write(root / "Cargo.toml", manifest(name, ["core_math"]))
        for index in range(modules):
            write(root / f"src/part{index:02}.rs",
                  MODULE.format(index=index, crate=name, modulus=7 + (number + index) % 11))
        declarations = "".join(f"pub mod part{i:02};\n" for i in range(modules))
        calls = " + ".join(f"part{i:02}::fold::<u64>(n, 3)" for i in range(modules))
        write(root / "src/lib.rs",
              f"{declarations}\npub fn summary(n: u64) -> u64 {{\n    {calls}\n}}\n\n"
              "#[cfg(test)]\nmod tests {\n    #[test]\n    fn summary_covers_every_part() {\n"
              f"        assert_eq!(super::summary(10), 27 * {modules});\n    }}\n}}\n"
              + workload)

    app = repo / "crates/app_cli"
    names = [f"mod_{f}" for f in FEATURES]
    write(app / "Cargo.toml", manifest("app_cli", ["core_math", *names]))
    total = " + ".join(f"{n}::summary(n)" for n in names)
    write(app / "src/lib.rs",
          f"pub fn total(n: u64) -> u64 {{\n    {total}\n}}\n\n"
          "#[cfg(test)]\nmod tests {\n    #[test]\n    fn total_includes_every_feature() {\n"
          f"        assert_eq!(super::total(10), 27 * {modules * len(FEATURES)});\n    }}\n}}\n"
          + workload)
    write(app / "src/main.rs", 'fn main() {\n    println!("{}", app_cli::total(10));\n}\n')

    run(["cargo", "generate-lockfile", "--offline"], repo)
    run([*GIT, "init", "--quiet", "-b", "main"], repo)
    run([*GIT, "add", "--all"], repo)
    run([*GIT, "commit", "--quiet", "-m", "heavy-gate fixture"], repo)


# --------------------------------------------------------------------------
# Tasks and the mock runner
# --------------------------------------------------------------------------

def task_specs():
    """(task id, crate, summary, {file: appended Rust})."""
    specs = []
    for number, feature in enumerate(FEATURES, 1):
        crate = f"mod_{feature}"
        code = (f"\npub fn {feature}_boost(n: u64) -> u64 {{\n    summary(n) + {number}\n}}\n\n"
                f"#[cfg(test)]\nmod {feature}_boost_tests {{\n    #[test]\n"
                f"    fn boost_adds_{number}() {{\n"
                f"        assert_eq!(super::{feature}_boost(10), super::summary(10) + {number});\n"
                "    }\n}\n")
        specs.append((f"{number:02}-{feature}", crate,
                      f"Add `{feature}_boost` and its unit test to {crate}.",
                      {f"crates/{crate}/src/lib.rs": code}))
    helper = ("\npub fn triple(value: u64) -> u64 {\n    value.saturating_mul(3)\n}\n\n"
              "#[cfg(test)]\nmod triple_tests {\n    #[test]\n    fn triples_and_saturates() {\n"
              "        assert_eq!(super::triple(4), 12);\n"
              "        assert_eq!(super::triple(u64::MAX), u64::MAX);\n    }\n}\n")
    specs.append(("07-core-helper", "core_math", "Add the `triple` helper to core_math.",
                  {"crates/core_math/src/lib.rs": helper}))
    wire = ("\npub fn report(n: u64) -> String {\n    format!(\"total={}\", total(n))\n}\n\n"
            "#[cfg(test)]\nmod report_tests {\n    #[test]\n    fn report_names_the_total() {\n"
            "        assert_eq!(super::report(10), format!(\"total={}\", super::total(10)));\n"
            "    }\n}\n")
    specs.append(("08-cli-wire", "app_cli", "Add `report` to app_cli and print it from main.",
                  {"crates/app_cli/src/lib.rs": wire}))
    return specs


RUNNER = '''#!/usr/bin/env python3
"""Offline stand-in for an agent: apply the task's edit, test it, land it."""
import json
import os
import pathlib
import re
import subprocess
import sys

specs = json.loads(pathlib.Path(__file__).with_name("edits.json").read_text())
found = re.search(r"HEAVY-TASK-ID: ([0-9a-z-]+)", sys.stdin.read())
if not found or found.group(1) not in specs:
    sys.exit("mock runner: no known task id in the prompt")
task = found.group(1)
spec = specs[task]
for name, code in spec["files"].items():
    path = pathlib.Path(name)
    text = path.read_text()
    if code not in text:
        path.write_text(text + code)
if task == "08-cli-wire":
    pathlib.Path("crates/app_cli/src/main.rs").write_text(
        'fn main() {\\n    println!("{}", app_cli::report(10));\\n}\\n')
env = dict(os.environ, CARGO_NET_OFFLINE="true")
subprocess.run(["cargo", "test", "--offline", "-q", "-p", spec["crate"]], env=env, check=True)
if os.path.exists(".swarm/land"):
    for attempt in range(5):
        done = subprocess.run(["sh", ".swarm/land"], capture_output=True, text=True)
        print(done.stdout + done.stderr, flush=True)
        if done.returncode == 0:
            break
        if done.returncode != 1:
            sys.exit(done.returncode)
    else:
        sys.exit("mock runner: could not land")
'''


def generate_tasks(work):
    tasks, edits = [], {}
    for task, crate, summary, files in task_specs():
        path = work / "tasks" / f"{task}.md"
        touched = ", ".join(f"`{name}`" for name in files)
        write(path, f"{summary}\n\nHEAVY-TASK-ID: {task}\n\nEdit only {touched}"
                    f"{' and `crates/app_cli/src/main.rs`' if crate == 'app_cli' else ''}.\n")
        tasks.append(path)
        edits[task] = {"crate": crate, "files": files}
    runner = work / "runner" / "mock_runner.py"
    write(runner, RUNNER)
    runner.chmod(0o755)
    write(runner.with_name("edits.json"), json.dumps(edits, indent=2))
    return tasks, runner


# --------------------------------------------------------------------------
# Running and measuring
# --------------------------------------------------------------------------

def supports_gate_cache(swarm):
    """Whether the binary's usage text lists the gate-cache flags."""
    done = run([swarm, "run", "--help"], None, check=False, timeout=30)
    flags = (done.stdout + "\n" + done.stderr).split()
    return done.returncode == 0 and {"--gate-cache", "--gate-cache-dir"}.issubset(flags)


def parse_report(path):
    """(per-agent rows, fields of the `# published` line) from swarm's results.tsv."""
    rows, published, header = [], {}, None
    if not path.exists():
        return rows, published
    for line in path.read_text().splitlines():
        fields = line.split("\t")
        if header is None:
            header = fields
        elif line.startswith("# published"):
            published = dict(f.split("=", 1) for f in fields if "=" in f)
        elif line.startswith("agent-"):
            rows.append(dict(zip(header, fields)))
    return rows, published


def verify(repo, branch, checkout, log):
    """Full-suite test of a published branch in a fresh clone."""
    started = time.monotonic()
    cloned = run([*GIT, "clone", "--quiet", "--branch", branch, str(repo), str(checkout)],
                 None, check=False)
    if cloned.returncode:
        write(log, cloned.stderr)
        return False, time.monotonic() - started
    done = run(TEST.split(), checkout, check=False, timeout=900)
    write(log, done.stdout + done.stderr)
    # All eight edits must be present, or a green suite proves nothing.
    complete = all(code in (checkout / name).read_text()
                   for _, _, _, files in task_specs() for name, code in files.items())
    elapsed = time.monotonic() - started
    shutil.rmtree(checkout, ignore_errors=True)
    return done.returncode == 0 and complete, elapsed


def run_once(args, repo, session, tasks, runner, arm, rep, label, extra):
    name = f"{arm}-rep{rep}-{label}"
    run_dir = session / name
    branch = f"heavy/{session.name}/{name}"
    command = [args.swarm, "run", str(repo), branch, str(run_dir), TEST,
               *ARMS[arm], *extra, "--timeout", "900", "--test-timeout", "600",
               *map(str, tasks), "--", sys.executable, str(runner)]
    started = time.monotonic()
    try:
        done = run(command, session, check=False, timeout=args.run_timeout)
        output, code = done.stdout + done.stderr, done.returncode
    except subprocess.TimeoutExpired:
        output, code = f"timed out after {args.run_timeout}s\n", -1
    wall = time.monotonic() - started
    arm_out = args.out / arm
    write(arm_out / f"rep{rep}-{label}.log", output)

    report = run_dir / "results.tsv"
    agents, published = parse_report(report)
    if report.exists():
        shutil.copyfile(report, arm_out / f"rep{rep}-{label}-swarm.tsv")
    gate_times = [float(a["test_s"]) for a in agents if float(a.get("test_s", 0)) > 0]
    narrowed = 0
    for log in run_dir.rglob("*.log"):
        # Worker trees hold build output; only swarm's own gate logs matter.
        if log.name == "test.log" and log.is_file():
            narrowed += log.read_text(errors="replace").startswith("affected tests:")
    hits = published.get("cache_hits", published.get("gate_cache_hits"))
    landed = int(published.get("landed", 0))
    passed, verify_s = False, 0.0
    if published:
        passed, verify_s = verify(repo, branch, session / f"verify-{name}",
                                  arm_out / f"rep{rep}-{label}-verify.log")
    ok = code == 0 and landed == len(tasks) and passed
    return {
        "arm": arm, "rep": rep, "pass": label, "status": "ok" if ok else "failed",
        "wall_s": round(wall, 3),
        "median_gate_s": round(statistics.median(gate_times), 3) if gate_times else None,
        "gate_runs": int(published["gates"]) if "gates" in published else None,
        "narrowed_gates": narrowed,
        "cache_hits": int(hits) if hits is not None else None,
        "landed": landed, "tasks": len(tasks),
        "full_suite": "pass" if passed else "fail", "verify_s": round(verify_s, 3),
    }


def median(rows, key):
    values = [r[key] for r in rows if r.get(key) is not None]
    return round(statistics.median(values), 3) if values else None


def summarize(arm, rows):
    """Headline numbers use the first pass; a cache repeat is reported apart."""
    first = [r for r in rows if r["pass"] == "first"]
    repeat = [r for r in rows if r["pass"] == "repeat"]
    hits = [r["cache_hits"] for r in rows if r["cache_hits"] is not None]
    return {
        "arm": arm, "status": "ok" if all(r["status"] == "ok" for r in rows) else "failed",
        "runs": len(rows), "wall_s": median(first, "wall_s"),
        "repeat_wall_s": median(repeat, "wall_s"),
        "median_gate_s": median(first, "median_gate_s"),
        "gate_runs": sum(r["gate_runs"] or 0 for r in rows),
        "narrowed_gates": sum(r["narrowed_gates"] for r in rows),
        "cache_hits": sum(hits) if hits else None,
        "full_suite_pass": f"{sum(r['full_suite'] == 'pass' for r in rows)}/{len(rows)}",
    }


def cell(value):
    return "-" if value is None else str(value)


def write_tsv(path, rows):
    lines = ["\t".join(COLUMNS)]
    lines += ["\t".join(cell(r.get(c)) for c in COLUMNS) for r in rows]
    write(path, "\n".join(lines) + "\n")


def write_summary(out, config, summaries):
    baseline = next((s.get("wall_s") for s in summaries
                     if s["arm"] == BASELINE and s["status"] == "ok"), None)
    for s in summaries:
        ok = s["status"] == "ok" and baseline and s.get("wall_s")
        s["speedup_vs_cold_serial"] = round(baseline / s["wall_s"], 2) if ok else None
        write(out / s["arm"] / "summary.json", json.dumps(s, indent=2) + "\n")
    write(out / "summary.json",
          json.dumps({"config": config, "arms": summaries}, indent=2) + "\n")
    columns = [
        ("Arm", "arm"), ("Status", "status"), ("Wall s", "wall_s"),
        ("Repeat wall s", "repeat_wall_s"), ("Median gate s", "median_gate_s"),
        ("Gate runs", "gate_runs"), ("Narrowed", "narrowed_gates"),
        ("Cache hits", "cache_hits"), ("Full suite", "full_suite_pass"),
        ("Speedup", "speedup_vs_cold_serial"),
    ]
    lines = ["# Heavy-gate benchmark", "",
             f"{config['reps']} rep(s), {config['modules']} modules per feature crate, "
             f"{config['test_ms']} ms fixed test cost per crate.", "",
             "| " + " | ".join(title for title, _ in columns) + " |",
             "|" + " --- |" * len(columns)]
    lines += ["| " + " | ".join(cell(s.get(key)) for _, key in columns) + " |"
              for s in summaries]
    lines += [f"\n{s['arm']}: {s['reason']}" for s in summaries if s.get("reason")]
    write(out / "summary.md", "\n".join(lines) + "\n")
    print("\n".join(lines))


def main():
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--work", required=True, type=pathlib.Path, help="scratch directory")
    parser.add_argument("--out", required=True, type=pathlib.Path, help="results directory")
    parser.add_argument("--swarm", required=True, help="compiled swarm binary")
    parser.add_argument("--reps", type=int, default=2)
    parser.add_argument("--arms", nargs="+", default=list(ARMS),
                        help=f"space- or comma-separated; choose from {', '.join(ARMS)}")
    parser.add_argument("--modules", type=int, default=12,
                        help="generated modules per feature crate (compile cost)")
    parser.add_argument("--test-ms", type=int, default=500,
                        help="fixed sleep in each crate's tests (test cost)")
    parser.add_argument("--run-timeout", type=int, default=1800,
                        help="seconds allowed for one swarm run")
    args = parser.parse_args()
    arms = [a for group in args.arms for a in group.split(",") if a]
    unknown = [a for a in arms if a not in ARMS]
    if unknown or not arms:
        parser.error(f"unknown arms: {', '.join(unknown) or '(none given)'}")
    if args.reps < 1 or args.modules < 1 or args.test_ms < 0:
        parser.error("--reps and --modules must be positive; --test-ms must not be negative")
    swarm = shutil.which(args.swarm)
    if not swarm:
        parser.error(f"swarm binary not found or not executable: {args.swarm}")
    args.swarm = os.path.abspath(swarm)
    args.out = args.out.resolve()
    work = args.work.resolve()
    work.mkdir(parents=True, exist_ok=True)
    args.out.mkdir(parents=True, exist_ok=True)

    repo = work / "heavy-repo"
    generate_repo(repo, args.modules, args.test_ms)
    tasks, runner = generate_tasks(work)
    session = work / f"session-{time.time_ns()}"
    session.mkdir()
    cache_supported = supports_gate_cache(args.swarm)

    rows = {arm: [] for arm in arms}
    skipped = {}
    if CACHE_ARM in arms and not cache_supported:
        skipped[CACHE_ARM] = "skipped: this swarm binary has no --gate-cache support"
    # Interleave arms across reps so machine drift affects them equally.
    for rep in range(1, args.reps + 1):
        for arm in arms:
            if arm in skipped:
                continue
            passes, extra = ["first"], []
            if arm == CACHE_ARM:
                # Same base and tasks again, against the cache the first pass filled.
                passes = ["first", "repeat"]
                extra = ["--gate-cache", "--gate-cache-dir", str(session / f"gate-cache-{rep}")]
            for label in passes:
                print(f"== {arm} rep {rep} ({label})", flush=True)
                row = run_once(args, repo, session, tasks, runner, arm, rep, label, extra)
                rows[arm].append(row)
                print(f"   {row['status']} wall={row['wall_s']}s "
                      f"full_suite={row['full_suite']}", flush=True)
                write_tsv(args.out / arm / "results.tsv", rows[arm])

    summaries = []
    for arm in arms:
        if arm in skipped:
            write_tsv(args.out / arm / "results.tsv", [])
            summaries.append({"arm": arm, "status": "skipped", "runs": 0,
                              "reason": skipped[arm]})
        else:
            summaries.append(summarize(arm, rows[arm]))
    config = {"reps": args.reps, "modules": args.modules, "test_ms": args.test_ms,
              "tasks": len(tasks), "test_command": TEST, "session": str(session),
              "gate_cache_supported": cache_supported}
    write_summary(args.out, config, summaries)
    return 1 if any(s["status"] == "failed" for s in summaries) else 0


if __name__ == "__main__":
    sys.exit(main())
