"""Compare a solo agent with one queued worker and, optionally, a planner and up to two workers.

See ablation.md for the design. `--dry-run` plays every arm with scripted
workers on a generated fixture repository. `--rehearse` plays the live goals
with scripted workers that apply private reference patches. Neither calls a
model.
"""
import argparse
import io
import itertools
import json
import math
import os
from pathlib import Path
import random
import shutil
from statistics import median
import sys
import tarfile
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from cases import LIMIT, MODEL, UNITS
from goals import ALL, BASES, DRY, LIVE, problems
import run as controller
from run import HERE, UV, WRAPPER, check, checkout, digest, freeze, git, solo, swarm
from worker import records, save, usage

ARMS = ("solo", "one", "team")
PAIR = ("solo", "one")
# Every arm may call an implementer three times: solo gets two corrections,
# the queue gets one resume and one authorized repair.
SOLO_TURNS = 3
# Fractions of the per-goal allowance at which solved goals are counted.
SPEND = (0.1, 0.25, 0.5, 1.0)


def schedule(keys, reps, seed, arms=ARMS):
    """Every (goal, repetition) block in shuffled order, with a shuffled arm order.

    Deal every permutation once before reusing an order. A complete deck
    balances position over six blocks for three arms or two blocks for a pair.
    """
    rng = random.Random(seed)
    blocks = [(key, rep) for rep in range(1, reps + 1) for key in sorted(keys)]
    rng.shuffle(blocks)
    orders = [list(p) for p in itertools.permutations(arms)]
    rng.shuffle(orders)
    return [(key, rep, arm) for i, (key, rep) in enumerate(blocks)
            for arm in orders[i % len(orders)]]


def choose(goals, names):
    """The goals named in a comma-separated list, in that order. Raises ValueError naming what is wrong."""
    keys = [name.strip() for name in names.split(",")]
    unknown = [key for key in keys if key not in goals]
    if unknown:
        raise ValueError(f"--goals names {', '.join(map(repr, unknown))}, not one of {', '.join(sorted(goals))}")
    if len(set(keys)) != len(keys):
        raise ValueError(f"--goals {names!r} names a goal twice")
    return {key: goals[key] for key in keys}


def fixture(folder, key):
    """A one-commit repository for a dry-run goal. Returns (path, commit)."""
    source = folder/"fixtures"/key
    if not source.exists():
        source.mkdir(parents=True)
        git(source, "init", "-q", "-b", "main")
        for name in DRY[key].files:
            (source/name).write_text("todo\n")
        git(source, "add", "--all")
        git(source, "commit", "-q", "-m", "Fixture")
    return source, git(source, "rev-parse", "HEAD").decode().strip()


def grade(root, key, tip, valid):
    """Run all three checks on the frozen result, exported away from the trial."""
    if not valid:
        return {}
    tree = root/"grade"
    tree.mkdir()
    # Export only the directories the goal touches; a whole repository can be large.
    paths = sorted({str(Path(name).parent) for name in ALL[key].files})
    paths = [] if "." in paths else ["--", *paths]
    with tarfile.open(fileobj=io.BytesIO(git(root/"repo", "archive", tip, *paths))) as archive:
        archive.extractall(tree, filter="data")
    return {kind: check(root, tree, key, kind, "grade") == 0 for kind in ("gate", "example", "hidden")}


def trial(folder, key, rep, arm, source, base, binary, runner, cli, effort, references=None):
    goal = ALL[key]
    root = folder/f"{key}-r{rep}-{arm}"
    if (root/"result.json").exists():
        return json.loads((root/"result.json").read_text())
    root.mkdir()
    os.environ.update(SWARM_HOME=str(root/"home"), UV_CACHE_DIR=str(folder/"uv"))
    (root/"home").mkdir()
    (root/"calls").mkdir()
    checkout(source, root/"repo", base)
    save(root/"config.json", dict(cli=cli, pair=key, arm=arm, effort=effort,
                                  references=str(references) if references else None))
    command = UV + [str(runner), str(root)]
    print(time.strftime("%H:%M:%S"), key, rep, arm, "start", flush=True)
    start = time.monotonic()
    if arm == "solo":
        claimed, _, actions = solo(root, key, command, start + LIMIT, turns=SOLO_TURNS)
    else:
        claimed, _, actions = swarm(root, key, command, start + LIMIT, binary, arm=arm)
    seconds = round(time.monotonic() - start, 2)
    tip, valid, changed = freeze(root, goal, arm, base)
    checks = grade(root, key, tip, valid)
    row = dict(pair=key, rep=rep, arm=arm, repo=goal.repo, category=goal.category, base=base, tip=tip,
               correct=valid and bool(checks) and all(checks.values()), claimed=bool(claimed),
               rescued=False, safe_stop=False, seconds=seconds, limit_s=LIMIT, limit_units=UNITS,
               checks=checks, scope=valid, changed=len(changed), actions=actions,
               usage=records(root), **usage(root))
    save(root/"result.json", row)
    print(key, rep, arm, actions, checks, seconds, row["units"], row["roles"], flush=True)
    return row


def passed(row):
    """Primary success: correct, inside both limits, with known usage."""
    return (row["correct"] and not row["rescued"] and row["seconds"] <= row["limit_s"]
            and row["units"] is not None and row["units"] <= row["limit_units"])


def sign_test(wins, losses):
    """One-sided exact probability of at least `wins` in wins+losses fair tosses."""
    n = wins + losses
    return sum(math.comb(n, k) for k in range(wins, n + 1)) / 2**n if n else 1.0


def compare(blocks, a, b):
    """Blocks where arm `a` alone passed, where `b` alone passed, and ties."""
    wins = sum(passed(block[a]) and not passed(block[b]) for block in blocks)
    losses = sum(passed(block[b]) and not passed(block[a]) for block in blocks)
    return wins, losses, len(blocks) - wins - losses


def within(rows, units):
    return sum(passed(r) and r["units"] <= units for r in rows)


def against_solo(blocks, arm):
    """Compare cost and time on the same successful goals, never on early failures."""
    pairs = [(b[arm], b["solo"]) for b in blocks if passed(b[arm]) and passed(b["solo"])]
    faster = sum(a["seconds"] < b["seconds"] for a, b in pairs)
    cheaper = sum(a["units"] < b["units"] for a, b in pairs)
    both = sum(a["seconds"] < b["seconds"] and a["units"] < b["units"] for a, b in pairs)

    def ratio(field):
        baseline = sum(b[field] for _, b in pairs)
        return f"{sum(a[field] for a, _ in pairs) / baseline:.3f}" if baseline else "n/a"

    return (f"| {arm} | {len(pairs)}/{len(blocks)} | {faster} | {cheaper} | {both} "
            f"| {ratio('seconds')} | {ratio('units')} |")


def render(rows, arms=ARMS):
    blocks = {}
    for row in rows:
        block = blocks.setdefault((row["pair"], row["rep"]), {})
        if row["arm"] not in arms or row["arm"] in block:
            raise ValueError(f"unexpected or duplicate arm in {row['pair']} repetition {row['rep']}")
        block[row["arm"]] = row
    if not blocks or any(set(block) != set(arms) for block in blocks.values()):
        raise ValueError("every goal repetition needs exactly one row per arm")
    repetitions = {}
    for key, rep in blocks:
        repetitions.setdefault(key, set()).add(rep)
    expected = set(range(1, len(blocks) // len(repetitions) + 1))
    if any(reps != expected for reps in repetitions.values()):
        raise ValueError("every goal needs the same repetitions starting at 1")
    blocks = [blocks[key] for key in sorted(blocks)]
    goals = sorted({row["pair"] for row in rows})
    title = "Three-arm ablation" if "team" in arms else "Solo Codex and one queued worker"
    reps = len(blocks) // len(goals)
    frequency = "once" if reps == 1 else f"{reps} times"
    lines = [f"# {title}", "",
             f"Each goal ran {frequency} per arm. A block covers one goal run once in every arm.", "",
             "| Arm | Solved | Raw correct | False claims | Median seconds | Median units | Total units | Calls |",
             "|---|---|---|---|---|---|---|---|"]
    by_arm = {arm: [block[arm] for block in blocks] for arm in arms}
    for arm, runs in by_arm.items():
        known = [r["units"] for r in runs if r["units"] is not None]
        complete = len(known) == len(runs)
        lines.append(
            f"| {arm} | {sum(map(passed, runs))}/{len(runs)} | {sum(r['correct'] for r in runs)}/{len(runs)} "
            f"| {sum(r['claimed'] and not r['correct'] for r in runs)} | {median(r['seconds'] for r in runs):.1f} "
            f"| {round(median(known)) if complete else 'unknown'} | {sum(known) if complete else 'unknown'} | {sum(r['calls'] for r in runs)} |")

    lines += ["", "## Compared with solo Codex", "",
              "Only goals both arms solved count here. Ratios divide the arm's total by solo's "
              "total on those goals. Values below 1 favor the queue. Units measure weighted tokens.",
              "", "| Arm | Both solved | Faster | Fewer units | Both advantages | Time ratio | Units ratio |",
              "|---|---|---|---|---|---|---|",
              *(against_solo(blocks, arm) for arm in arms if arm != "solo"),
              "", "## Solved within a share of the allowance", "",
              "| Arm | " + " | ".join(f"{int(s*100)}%" for s in SPEND) + " |",
              "|---|" + "---|" * len(SPEND)]
    limit = rows[0]["limit_units"]
    for arm, runs in by_arm.items():
        lines.append(f"| {arm} | " + " | ".join(str(within(runs, s * limit)) for s in SPEND) + " |")

    lines += ["", "## Block by block", "",
              "| Comparison | First alone | Second alone | Ties | One-sided sign test |", "|---|---|---|---|---|"]
    for a, b in (("one", "solo"), ("team", "one"), ("team", "solo")):
        if a not in arms:
            continue
        wins, losses, ties = compare(blocks, a, b)
        lines.append(f"| {a} against {b} | {wins} | {losses} | {ties} | {sign_test(wins, losses):.3f} |")

    if "team" not in arms:
        return "\n".join(lines)
    # The pre-registered question: does a second worker pay for itself?
    wins, losses, _ = compare(blocks, "team", "one")
    known = sorted(r["units"] for r in by_arm["one"] if r["units"] is not None)
    if len(known) != len(blocks):
        lines += ["", "## Decision", "",
                  "One-worker usage is incomplete. Comparable spend cannot be established. Keep one worker as the default."]
        return "\n".join(lines)
    matched = known[(3 * len(known)) // 4]
    at_match = within(by_arm["team"], matched), within(by_arm["one"], matched)
    better = sign_test(wins, losses) <= 0.05 and at_match[0] >= at_match[1]
    lines += ["", "## Decision", "",
              f"At the one-worker arm's upper-quartile spend ({matched} units) two workers solved "
              f"{at_match[0]} blocks and one worker {at_match[1]}.",
              "**Two workers beat one at comparable spend.**" if better else
              "**Two workers did not beat one at comparable spend.** Keep one worker as the default."]
    return "\n".join(lines)


def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument("folder", type=Path, help="a new private directory under /private/tmp")
    p.add_argument("--dry-run", action="store_true", help="scripted workers on fixture goals, no model calls")
    p.add_argument("--solo-vs-one", action="store_true",
                   help="run only solo Codex and one queued worker, skipping the team arm")
    p.add_argument("--rehearse", type=Path, metavar="REFERENCES",
                   help="live goals with scripted workers that apply <key>.patch from this private directory")
    p.add_argument("--swift-app", type=Path, help="the Swift/Xcode app checkout, for a live run")
    p.add_argument("--goals", metavar="KEYS",
                   help="comma-separated goal keys to run, such as W1,W4,K1,K4 for a pilot (default: every goal)")
    p.add_argument("--reps", type=int, default=3)
    p.add_argument("--seed", type=int, default=20261215)
    p.add_argument("--effort", default="medium")
    p.add_argument("--swarm", type=Path, default=HERE.parents[1]/"target/debug/swarm")
    p.add_argument("--codex", default=os.environ.get("CODEX_APP_RUNTIME_CLI_PATH") or shutil.which("codex"))
    args = p.parse_args()
    if args.reps < 1:
        p.error(f"--reps must be positive, got {args.reps}")
    folder = args.folder.resolve()
    if not folder.is_relative_to("/private/tmp"):
        p.error(f"{folder} is not under /private/tmp; use a private directory there")
    goals = DRY if args.dry_run else LIVE
    if not goals:
        p.error("no live goals are registered in goals.py; write and validate them first (see ablation.md)")
    if args.goals:
        try:
            goals = choose(goals, args.goals)
        except ValueError as error:
            p.error(str(error))
    if found := problems(goals):
        p.error("goals.py: " + "; ".join(found))
    if args.dry_run and args.rehearse:
        p.error("--dry-run and --rehearse are different runs; pass one")
    scripted = args.dry_run or args.rehearse
    if any(goal.source == "swift-app" for goal in goals.values()) and not args.swift_app:
        p.error("Swift/Xcode app goals need --swift-app, the Swift/Xcode app checkout")
    if not scripted and not args.codex:
        p.error("a live run needs --codex")
    if args.rehearse and HERE.parents[1] in args.rehearse.resolve().parents:
        p.error(f"{args.rehearse} is inside the repository; reference solutions must stay outside it")
    binary = args.swarm.resolve()
    if not binary.is_file():
        p.error(f"{binary} does not exist; run cargo build --locked -p swarm-cli or pass --swarm")
    os.umask(0o077)
    folder.mkdir(exist_ok=True, mode=0o700)
    # Workers and checks run from a copy of the harness made when the run starts,
    # so editing these files while it runs cannot change or break it.
    harness = folder/"harness"
    if not harness.exists():
        shutil.copytree(HERE, harness, ignore=shutil.ignore_patterns("__pycache__"))
        shutil.copy(WRAPPER, harness/"gate-sandbox.sh")
    controller.WRAPPER = harness/"gate-sandbox.sh"
    runner = harness/("experiments/scripted.py" if scripted else "worker.py")
    arms = PAIR if args.solo_vs_one else ARMS
    order = schedule(goals, args.reps, args.seed, arms)
    plan = dict(arms=arms, order=order, seed=args.seed, reps=args.reps, dry_run=args.dry_run,
                rehearsal=bool(args.rehearse), bases={} if args.dry_run else BASES,
                model="scripted" if scripted else MODEL, effort=args.effort,
                solo_turns=SOLO_TURNS, limit_s=LIMIT, limit_units=UNITS,
                hashes={f.name: digest(f) for f in [binary, WRAPPER, Path(__file__), *HERE.glob("experiments/*.py"),
                                                    *HERE.glob("*.py")]})
    frozen = folder/"plan.json"
    if frozen.exists() and json.loads(frozen.read_text()) != json.loads(json.dumps(plan)):
        p.error(f"{frozen} records a different plan; use a new directory")
    save(frozen, plan)
    rows = []
    for key, rep, arm in order:
        if args.dry_run:
            source, base = fixture(folder, key)
        else:
            name = goals[key].source
            source = HERE.parents[1] if name == "swarmspace" else args.swift_app.resolve()
            base = BASES[name]
        rows.append(trial(folder, key, rep, arm, source, base, binary, runner, args.codex, args.effort,
                          args.rehearse.resolve() if args.rehearse else None))
        save(folder/"rows.json", rows)
    report = render(rows, arms)
    (folder/"report.md").write_text(report + "\n")
    print(report)


if __name__ == "__main__":
    main()
