"""Find inputs on which independent results for one goal behave differently.

Every candidate here already passed the goal's public example. Each goal has
probe inputs with no expected values (goals.py). A probe is "split" when the
candidates do not all give the same output. The question this answers: does a
candidate that disagrees with the others tend to be one that fails the hidden
check? Calls no model.

    disagree.py run <folder>              a finished ablation run
    disagree.py patches <dir> --swift-app P  base plus each <key>*.patch in a private directory
"""
import argparse
from collections import Counter
import json
from pathlib import Path
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from goals import BASES, LIVE
from run import HERE, WRAPPER, checkout, git

CRASH = "<crashed>"
NO_BUILD = "<does not build>"
NOT_RUN = "<not run: too many crashes>"
# Each restart recompiles, so a candidate that crashes on most probes is cut short.
MAX_RESTARTS = 40


def run_probes(goal, tree, scratch):
    """{index: (label, output)} for one candidate, or None if the probes do not build in it."""
    script = scratch/"probes.sh"
    script.write_text(goal.probes)

    def call(start):
        done = subprocess.run(["sh", str(WRAPPER), "sh", str(script), str(start)], cwd=tree,
                              capture_output=True, text=True, timeout=300)
        lines, count = {}, None
        for line in done.stdout.splitlines():
            index, _, rest = line.partition("\t")
            if index == "#":
                count = int(rest)
            elif index.isdigit() and "\t" in rest:
                label, _, value = rest.partition("\t")
                lines[int(index)] = (label, value)
        return lines, count

    outputs, count = call(0)
    if count is None:
        # Either nothing built, or a probe stopped the program. Count without evaluating any.
        _, count = call(10**12)
        if count is None:
            return None
        restarts = 0
        while len(outputs) < count:
            # The probe after the last one printed stopped the program. Mark it and
            # carry on from the next; a restart that crashes at once adds nothing.
            stopped = max(outputs, default=-1) + 1
            outputs[stopped] = ("", CRASH)
            restarts += 1
            if restarts > MAX_RESTARTS:
                for index in range(stopped + 1, count):
                    outputs[index] = ("", NOT_RUN)
            elif stopped + 1 < count:
                more, _ = call(stopped + 1)
                outputs.update(more)
    return outputs


def compare(outputs):
    """outputs: {candidate: {index: (label, value)} or None}.

    Returns (splits, odd). splits lists each probe that got more than one
    answer as (index, label, {value: [candidates]}). odd counts, per
    candidate, the probes where it differs from an answer most candidates gave;
    a probe with no single most common answer counts against everyone.
    """
    built = {name: out for name, out in outputs.items() if out is not None}
    odd = {name: 0 for name in outputs}
    splits = []
    indexes = sorted({index for out in built.values() for index in out})
    for index in indexes:
        answers = {}
        label = ""
        for name, out in outputs.items():
            if out is None:
                value = NO_BUILD
            else:
                found, value = out.get(index, ("", CRASH))
                label = label or found
            answers.setdefault(value, []).append(name)
        if len(answers) < 2:
            continue
        splits.append((index, label, answers))
        sizes = sorted((len(names) for names in answers.values()), reverse=True)
        leader = None if sizes[0] == sizes[1] else max(answers, key=lambda value: len(answers[value]))
        for value, names in answers.items():
            if value != leader:
                for name in names:
                    odd[name] += 1
    return splits, odd


def summarize(outputs, hidden):
    probes = max((len(out) for out in outputs.values() if out is not None), default=0)
    unbuilt = sorted(name for name, out in outputs.items() if out is None)
    return (*compare(outputs), hidden, probes, unbuilt)


def render(results):
    """results: {goal: (splits, odd, hidden, probes, unbuilt)} with hidden = {candidate: bool}."""
    table = Counter()
    lines = ["# Disagreement between results that passed the public example", ""]
    detail = []
    for key in sorted(results):
        splits, odd, hidden, probes, unbuilt = results[key]
        failing = sorted(name for name, ok in hidden.items() if not ok)
        for name, ok in hidden.items():
            table[odd[name] > 0, ok] += 1
        detail += [f"## {key}", "",
                   f"{len(hidden)} candidates, {len(failing)} failing the hidden check"
                   + (f" ({', '.join(failing)})" if failing else "")
                   + f". {len(splits)} of {probes} probes split."
                   + (f" The probes do not build in: {', '.join(unbuilt)}." if unbuilt else ""), ""]
        if splits:
            detail += ["| Candidate | Hidden check | Probes where it disagrees |", "|---|---|---|"]
            detail += [f"| {name} | {'pass' if hidden[name] else 'FAIL'} | {odd[name]} |" for name in sorted(hidden)]
            detail.append("")
            for index, label, answers in splits[:6]:
                detail.append(f"- `{label}`")
                for value, names in sorted(answers.items(), key=lambda item: -len(item[1])):
                    shown = value if len(value) <= 90 else value[:87] + "..."
                    detail.append(f"  - `{shown}` from {', '.join(sorted(names))}")
            if len(splits) > 6:
                detail.append(f"- and {len(splits) - 6} more")
            detail.append("")
    flagged_bad, flagged_good = table[True, False], table[True, True]
    quiet_bad, quiet_good = table[False, False], table[False, True]
    goals_with_failure = [k for k, value in results.items() if not all(value[2].values())]
    caught = [k for k in goals_with_failure if results[k][0]]
    alarms = [k for k, value in results.items() if value[0] and all(value[2].values())]
    lines += ["| | Fails the hidden check | Passes it |", "|---|---|---|",
              f"| Disagrees on at least one probe | {flagged_bad} | {flagged_good} |",
              f"| Agrees on every probe | {quiet_bad} | {quiet_good} |", "",
              f"Goals with a failing candidate: {len(goals_with_failure)}. "
              f"Of those, goals where some probe split: {len(caught)}.",
              f"Goals where every candidate passes but a probe still split: {len(alarms)}"
              + (f" ({', '.join(sorted(alarms))})." if alarms else "."), ""]
    return "\n".join(lines + detail)


def check(goal, kind, tree, scratch):
    file = scratch/(kind + ".sh")
    file.write_text(goal.checks[kind])
    return subprocess.run(["sh", str(WRAPPER), "sh", str(file)], cwd=tree,
                          capture_output=True, timeout=300).returncode == 0


def from_run(folder):
    """Candidates from a finished run: every graded result that passed the public example."""
    rows = json.loads((folder/"rows.json").read_text())
    results = {}
    with tempfile.TemporaryDirectory(dir="/private/tmp", prefix="swarm-probe-") as tmp:
        for key in sorted({row["pair"] for row in rows}):
            goal = LIVE[key]
            outputs, hidden = {}, {}
            for row in rows:
                tree = folder/f"{key}-r{row['rep']}-{row['arm']}"/"grade"
                if row["pair"] != key or not row["checks"].get("example") or not tree.is_dir():
                    continue
                name = f"{row['arm']}-{row['rep']}"
                outputs[name] = run_probes(goal, tree, Path(tmp))
                hidden[name] = bool(row["checks"].get("hidden"))
            if len(outputs) > 1:
                results[key] = summarize(outputs, hidden)
    return results


def from_patches(directory, swift_app, keys):
    """Candidates from patches: <key>.patch and every <key>.<name>.patch, each on a fresh base."""
    results = {}
    for key in keys or sorted(LIVE):
        goal = LIVE[key]
        patches = sorted(directory.glob(f"{key}.patch")) + sorted(directory.glob(f"{key}.*.patch"))
        if len(patches) < 2:
            continue
        source = HERE.parents[1] if goal.source == "swarmspace" else swift_app
        outputs, hidden = {}, {}
        with tempfile.TemporaryDirectory(dir="/private/tmp", prefix="swarm-probe-") as tmp:
            for patch in patches:
                name = patch.name[len(key) + 1:-len(".patch")] or "reference"
                tree = Path(tmp)/name
                scratch = Path(tmp)/(name + "-scratch")
                scratch.mkdir()
                checkout(source, tree, BASES[goal.source])
                git(tree, "apply", str(patch))
                if not check(goal, "example", tree, scratch):
                    print(f"{key} {name}: fails the public example, left out", flush=True)
                    continue
                outputs[name] = run_probes(goal, tree, scratch)
                hidden[name] = check(goal, "hidden", tree, scratch)
        print(key, "compared", len(outputs), "candidates", flush=True)
        if len(outputs) > 1:
            results[key] = summarize(outputs, hidden)
    return results


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = p.add_subparsers(dest="mode", required=True)
    run = sub.add_parser("run")
    run.add_argument("folder", type=Path)
    patches = sub.add_parser("patches")
    patches.add_argument("directory", type=Path)
    patches.add_argument("--swift-app", type=Path, required=True)
    patches.add_argument("keys", nargs="*")
    args = p.parse_args()
    if args.mode == "run":
        results = from_run(args.folder.resolve())
    else:
        if HERE.parents[1] in args.directory.resolve().parents:
            p.error(f"{args.directory} is inside the repository; candidate patches must stay outside it")
        results = from_patches(args.directory.resolve(), args.swift_app.resolve(), args.keys)
    if not results:
        sys.exit("nothing to compare: no goal has two candidates that passed its public example")
    print(render(results))


if __name__ == "__main__":
    main()
