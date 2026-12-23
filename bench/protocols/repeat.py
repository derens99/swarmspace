"""Repeat `swarm run` arms on the lab fixtures and summarise them with statistics.

  run   <work> <results> [--reps 5] [--only fixture:arm ...] [-- <extra swarm flags>]
  table <results> [--format markdown|tsv|json]

`run` defaults to `--reps 5` (override with `--reps N` / `-n N`) to avoid noisy
n=1 measurements, cycling through arms per repetition so no arm gets a time of
day to itself. It keeps each run's results.tsv, summary.json, accept.json, and
cost.json under <results>/<fixture>/<arm>/run-N and skips runs already present.

Extra flags for `swarm run` (such as `--union=append-only`,
`--protect-mode semantic`, `--protect-mode strict`, `--hedge`, `--warm-workers`
or `--gate-lanes 4`) can be forwarded via `-- <flags...>` or `--extra "<flags>"`.
"""
import argparse
import json
import math
import pathlib
import shlex
import shutil
import statistics
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent
if str(HERE) not in sys.path:
    sys.path.insert(0, str(HERE))

from lab import ARMS, DEFAULT_ARMS, DEFAULT_FIXTURES, FIXTURES  # noqa: E402
from historical import require_030, retired_flags  # noqa: E402

SWARM = HERE.parents[1] / "target" / "debug" / "swarm"
RUNNER = HERE / "haiku.sh"
GATE = "python3 -B -m unittest discover -s tests -t ."
DEFAULT_REPS = 5


def lab(fixture, *args):
    return subprocess.run(
        [sys.executable, str(HERE / "lab.py"), "--fixture", fixture, *args],
        capture_output=True, text=True)


def cost_of(run):
    """Sum the cost of all agent attempts, repairs and tournament merges.

    A resumed agent leaves each earlier attempt in a parked-agent log.

    >>> from tempfile import TemporaryDirectory
    >>> with TemporaryDirectory() as directory:
    ...     run = pathlib.Path(directory)
    ...     agent = run / "agent-1"
    ...     agent.mkdir()
    ...     for name, cost in [("parked-agent.log", 0.75),
    ...                        ("parked-agent-2.log", 0.5), ("agent.log", 0.25)]:
    ...         _ = (agent / name).write_text(json.dumps({"total_cost_usd": cost}))
    ...     cost_of(run)
    {'cost_usd': 1.5, 'logs_with_cost': 3, 'logs_without_cost': 0}
    """
    total, missing, found = 0.0, 0, 0
    for log in [*run.glob("agent-*/agent.log"), *run.glob("agent-*/repair.log"),
                *run.glob("agent-*/parked-agent.log"),
                *run.glob("agent-*/parked-agent-[0-9]*.log"),
                *run.glob("tournament/fuse-*/fuse-runner.log")]:
        try:
            value = json.loads(log.read_text().strip().splitlines()[-1])["total_cost_usd"]
            if value is None:
                missing += 1
            else:
                total += float(value)
                found += 1
        except (ValueError, IndexError, KeyError, TypeError):
            missing += 1
    return {
        "cost_usd": round(total, 6) if found or missing == 0 else None,
        "logs_with_cost": found,
        "logs_without_cost": missing,
    }


def resolve_targets(args):
    """Resolve the ordered list of (fixture, arm, base_flags) pairs to execute."""
    if args.only:
        targets = []
        for spec in args.only:
            if ":" not in spec:
                sys.exit(f"invalid --only entry {spec!r}: expected <fixture>:<arm>")
            fixture, arm = spec.split(":", 1)
            if not (HERE / fixture / "tasks").is_dir():
                sys.exit(f"unknown fixture {fixture!r} (no {HERE / fixture / 'tasks'})")
            if arm in ARMS:
                flags = list(ARMS[arm])
            elif args.extra_flags:
                flags = []
            else:
                known = ", ".join(ARMS)
                sys.exit(f"unknown arm {arm!r} (known: {known}; or pass extra flags after --)")
            targets.append((fixture, arm, flags))
        return targets

    fixtures = args.fixtures or list(DEFAULT_FIXTURES)
    arms = args.arms or list(DEFAULT_ARMS)
    for fixture in fixtures:
        if not (HERE / fixture / "tasks").is_dir():
            sys.exit(f"unknown fixture {fixture!r}")
    for arm in arms:
        if arm not in ARMS:
            sys.exit(f"unknown arm {arm!r} (known: {', '.join(ARMS)})")
    return [(fixture, arm, list(ARMS[arm])) for fixture in fixtures for arm in arms]


def build_swarm_cmd(swarm_bin, base, branch, run_dir, gate, flags, timeout, tasks, runner):
    return [
        str(swarm_bin), "run", str(base), branch, str(run_dir), gate,
        *flags, "--timeout", str(timeout), *tasks, "--", str(runner),
    ]


def one(work, results, fixture, arm, flags, rep, args):
    stored_arm = args.arm_name or arm
    kept = results / fixture / stored_arm / f"run-{rep}"
    if (kept / "summary.json").exists():
        return
    base = work / f"{fixture}-base"
    branch = f"repeat/{stored_arm}-{rep}"
    run_dir = work / f"{fixture}-{stored_arm}-{rep}"
    tasks = sorted(str(task) for task in (HERE / fixture / "tasks").glob("*.md"))
    cmd = build_swarm_cmd(
        args.swarm, base, branch, run_dir, args.gate, flags, args.timeout, tasks, args.runner
    )
    if args.dry_run:
        print(f"[dry-run] {fixture}:{stored_arm} run-{rep}: {shlex.join(cmd)}", flush=True)
        return
    if not base.exists():
        made = lab(fixture, "init", str(base))
        if made.returncode:
            sys.exit(made.stderr)
    subprocess.run(["git", "branch", "-D", branch], cwd=base, capture_output=True)
    shutil.rmtree(run_dir, ignore_errors=True)
    done = subprocess.run(cmd, capture_output=True, text=True)
    if not (run_dir / "summary.json").exists():
        print(f"{fixture} {stored_arm} {rep}: no summary (exit {done.returncode}): "
              f"{done.stderr.strip()[-300:]}", flush=True)
        return
    kept.mkdir(parents=True, exist_ok=True)
    for name in ["results.tsv", "summary.json"]:
        if (run_dir / name).exists():
            shutil.copy(run_dir / name, kept / name)
    accepted = lab(fixture, "accept", str(base), branch).stdout.strip() or "{}"
    (kept / "accept.json").write_text(accepted.splitlines()[-1] + "\n")
    cost = cost_of(run_dir) | {"exit": done.returncode}
    (kept / "cost.json").write_text(json.dumps(cost) + "\n")
    summary = json.loads((kept / "summary.json").read_text())
    cost_str = f"{cost['cost_usd']:.4f}" if cost.get("cost_usd") is not None else "n/a"
    print(f"{fixture} {stored_arm} {rep}: landed {summary['landed']}/{summary.get('submitted', '?')} "
          f"repaired {summary.get('repaired', 0)} gates {summary.get('gates', 0)} "
          f"wall {summary['wall_s']} cost {cost_str}", flush=True)


def run(args):
    work, results = pathlib.Path(args.work).resolve(), pathlib.Path(args.results).resolve()
    targets = resolve_targets(args)
    if args.arm_name and len(targets) > 1:
        sys.exit("--arm-name can only be used when running a single fixture:arm target")
    retired = retired_flags([flag for _, _, flags in targets for flag in flags] + args.extra_flags)
    if retired:
        require_030(args.swarm, "repeat comparison using " + ", ".join(retired))
    if not args.dry_run:
        work.mkdir(parents=True, exist_ok=True)
    for rep in range(1, args.reps + 1):
        for fixture, arm, base_flags in targets:
            one(work, results, fixture, arm, [*base_flags, *args.extra_flags], rep, args)


def percentile(values, q):
    """Linear-interpolated percentile (q in [0, 1]) over a non-empty list."""
    ordered = sorted(values)
    if len(ordered) == 1:
        return float(ordered[0])
    pos = q * (len(ordered) - 1)
    low = math.floor(pos)
    high = math.ceil(pos)
    if low == high:
        return float(ordered[low])
    weight = pos - low
    return float(ordered[low] * (1.0 - weight) + ordered[high] * weight)


def summarize(values):
    """Return median, mean, p95, min, max statistics for a sequence of numbers."""
    clean = [float(v) for v in values if v is not None]
    if not clean:
        return None
    return {
        "n": len(clean),
        "median": round(statistics.median(clean), 6),
        "mean": round(statistics.fmean(clean), 6),
        "p95": round(percentile(clean, 0.95), 6),
        "min": round(min(clean), 6),
        "max": round(max(clean), 6),
    }


def fmt_stat(stat, digits=1, pct=False):
    if not stat:
        return "—"
    scale = 100.0 if pct else 1.0
    suffix = "%" if pct else ""
    show = lambda v: f"{v * scale:.{digits}f}{suffix}"
    if stat["min"] == stat["max"]:
        return show(stat["median"])
    return (
        f"{show(stat['median'])} / {show(stat['mean'])} / {show(stat['p95'])} "
        f"[{show(stat['min'])}–{show(stat['max'])}]"
    )


def discover_groups(results):
    """Discover all (fixture, arm) pairs under results, known ones first."""
    if not results.is_dir():
        return []
    found_fixtures = [p.name for p in results.iterdir() if p.is_dir()]
    ordered_fixtures = [f for f in FIXTURES if f in found_fixtures]
    ordered_fixtures += sorted(f for f in found_fixtures if f not in ordered_fixtures)

    groups = []
    for fixture in ordered_fixtures:
        fdir = results / fixture
        found_arms = [p.name for p in fdir.iterdir() if p.is_dir()]
        ordered_arms = [a for a in ARMS if a in found_arms]
        ordered_arms += sorted(a for a in found_arms if a not in ordered_arms)
        for arm in ordered_arms:
            groups.append((fixture, arm))
    return groups


def collect_records(results):
    records = []
    for fixture, arm in discover_groups(results):
        rows = []
        run_dirs = sorted(
            (results / fixture / arm).glob("run-*"),
            key=lambda p: (int(p.name.split("-")[1]) if p.name.split("-")[1].isdigit() else 0, p.name),
        )
        for kept in run_dirs:
            summary_path = kept / "summary.json"
            if not summary_path.exists():
                continue
            summary = json.loads(summary_path.read_text())
            accept_path = kept / "accept.json"
            accept = json.loads(accept_path.read_text()) if accept_path.exists() else {}
            cost_path = kept / "cost.json"
            cost = json.loads(cost_path.read_text()) if cost_path.exists() else {}
            rows.append((summary, accept, cost))
        if not rows:
            continue

        count = len(rows)
        task_dir = HERE / fixture / "tasks"
        expected_tasks = len(list(task_dir.glob("*.md"))) if task_dir.is_dir() else None

        land_rates = []
        full_land = 0
        for s, _, _ in rows:
            denom = expected_tasks or s.get("submitted") or 0
            landed = s.get("landed", 0)
            if denom > 0:
                land_rates.append(landed / denom)
                if landed >= denom:
                    full_land += 1

        all_accept = sum(
            bool(a.get("of")) and a.get("passed") == a.get("of")
            for _, a, _ in rows
        )
        costs = [
            c["cost_usd"]
            for _, _, c in rows
            if isinstance(c, dict) and c.get("cost_usd") is not None
        ]

        records.append({
            "fixture": fixture,
            "arm": arm,
            "runs": count,
            "expected_tasks": expected_tasks,
            "full_land": full_land,
            "all_accept": all_accept,
            "land_rate": summarize(land_rates),
            "wall_s": summarize([s.get("wall_s") for s, _, _ in rows]),
            "gates": summarize([s.get("gates") for s, _, _ in rows]),
            "repaired": summarize([s.get("repaired") for s, _, _ in rows]),
            "agent_s_total": summarize([s.get("agent_s_total") for s, _, _ in rows]),
            "land_calls": summarize([s.get("land_calls") for s, _, _ in rows if "land_calls" in s]),
            "cost_usd": summarize(costs),
        })
    return records


def print_markdown(records):
    has_cost = any(r["cost_usd"] is not None for r in records)
    headers = [
        "Fixture", "Arm", "Runs", "Full land", "Held-out",
        "Land rate (med/mean/p95 [min–max])",
        "Wall s (med/mean/p95 [min–max])",
        "Gates (med/mean/p95 [min–max])",
        "Repairs (med/mean/p95 [min–max])",
    ]
    if has_cost:
        headers.append("Cost $ (med/mean/p95 [min–max])")
    print("| " + " | ".join(headers) + " |")
    print("| " + " | ".join("---" for _ in headers) + " |")
    for r in records:
        cols = [
            r["fixture"],
            r["arm"],
            str(r["runs"]),
            f"{r['full_land']}/{r['runs']}",
            f"{r['all_accept']}/{r['runs']}",
            fmt_stat(r["land_rate"], digits=1, pct=True),
            fmt_stat(r["wall_s"], digits=1),
            fmt_stat(r["gates"], digits=1),
            fmt_stat(r["repaired"], digits=1),
        ]
        if has_cost:
            cols.append(fmt_stat(r["cost_usd"], digits=3))
        print("| " + " | ".join(cols) + " |")


def print_tsv(records):
    metrics = ["wall_s", "land_rate", "gates", "repaired", "cost_usd"]
    stat_fields = ["median", "mean", "p95", "min", "max"]
    header = ["fixture", "arm", "runs", "full_land", "all_accept"]
    for m in metrics:
        for f in stat_fields:
            header.append(f"{m}_{f}")
    print("\t".join(header))
    for r in records:
        row = [
            r["fixture"], r["arm"], str(r["runs"]),
            str(r["full_land"]), str(r["all_accept"]),
        ]
        for m in metrics:
            stat = r[m]
            for f in stat_fields:
                row.append("" if stat is None else f"{stat[f]:.6g}")
        print("\t".join(row))


def table(args):
    records = collect_records(pathlib.Path(args.results))
    if args.format == "json":
        print(json.dumps(records, indent=2))
    elif args.format == "tsv":
        print_tsv(records)
    else:
        print_markdown(records)


def split_extra_flags(argv):
    """Split argv on '--' so arbitrary extra swarm flags pass through untouched."""
    if "--" in argv:
        idx = argv.index("--")
        return argv[:idx], argv[idx + 1:]
    return argv, []


def main(argv=None):
    raw_argv = list(sys.argv[1:] if argv is None else argv)
    cli_argv, passthrough = split_extra_flags(raw_argv)

    parser = argparse.ArgumentParser(
        description=__doc__,
        formatter_class=argparse.RawDescriptionHelpFormatter,
    )
    sub = parser.add_subparsers(required=True)

    p = sub.add_parser("run", help="run repeated benchmark arms")
    p.add_argument("work", help="scratch directory outside this repository")
    p.add_argument("results", help="directory to store run outputs")
    p.add_argument("-n", "--reps", type=int, default=DEFAULT_REPS,
                   help=f"repetitions per arm (default: {DEFAULT_REPS})")
    p.add_argument("--fixtures", nargs="+", choices=FIXTURES,
                   help="fixtures to run when --only is omitted")
    p.add_argument("--arms", nargs="+", choices=list(ARMS),
                   help="registered arms to run when --only is omitted")
    p.add_argument("--only", nargs="*",
                   help="specific fixture:arm pairs to run (e.g. fixture-scale:tournament)")
    p.add_argument("--arm-name",
                   help="custom result directory name when forwarding extra flags on one target")
    p.add_argument("--extra", default="",
                   help="quoted string of extra swarm run flags to forward")
    p.add_argument("--swarm-flag", action="append", default=[],
                   help="single extra swarm run flag to forward (repeatable)")
    p.add_argument("--swarm", default=str(SWARM),
                   help="path to swarm binary")
    p.add_argument("--runner", default=str(RUNNER),
                   help="path to worker runner script (default: haiku.sh)")
    p.add_argument("--gate", default=GATE,
                   help="gate test command passed to swarm run")
    p.add_argument("--timeout", type=int, default=300,
                   help="per-worker timeout in seconds (default: 300)")
    p.add_argument("--dry-run", action="store_true",
                   help="print swarm run commands without executing")
    p.set_defaults(func=run)

    p = sub.add_parser("table", help="summarise collected results with statistics")
    p.add_argument("results", help="results directory written by `run`")
    p.add_argument("--format", choices=["markdown", "tsv", "json"], default="markdown",
                   help="output format (default: markdown)")
    p.set_defaults(func=table)

    args = parser.parse_args(cli_argv)
    if args.func is run:
        extra = []
        if args.extra:
            extra.extend(shlex.split(args.extra))
        extra.extend(args.swarm_flag)
        extra.extend(passthrough)
        args.extra_flags = extra
    args.func(args)


if __name__ == "__main__":
    main()
