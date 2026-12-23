"""One issue at a time. Independent investigators use Swarm mail to advise one editor."""
from pathlib import Path
import json
import os
import re
import shlex
import stat
import time

import provider_backlog as bench
import provider_authored

ROLES = {
    "diagnose": "Trace the root cause. Suggest a concrete minimal implementation, naming the relevant code.",
    "challenge": "Find an edge case beyond the public example. Trace it and explain how to avoid a partial fix.",
    "compatibility": "Check callers and surrounding behavior for regression risks. Recommend safeguards.",
    "alternatives": "Develop an alternative algorithm and compare correctness on boundary inputs.",
}
OPTIONS = dict(mode=("focus",), effort=("medium", "low"), agents=tuple(range(1, len(ROLES) + 2)))
PARALLEL = {
    **ROLES,
    "representation": "Check internal state invariants before and after the operation.",
    "minimal": "Find the smallest safe change and any unintended effects of a broader change.",
    "trace": "Trace execution on a nontrivial input. Predict a concrete expected result.",
    "boundary": "Examine exceptional or boundary inputs; propose a discriminating example.",
    "integration": "Inspect related methods and identify inconsistencies a local change might leave.",
}
TOGETHER = dict(mode=("together",), effort=OPTIONS["effort"], agents=tuple(range(1, 11)),
                start=(1, 6, 11, 16))

WORKSHOP = dict(mode=("workshop",), effort=OPTIONS["effort"], agents=tuple(range(3, 11)),
                issue=tuple(bench.IDS))
SINGLE_MODES = {"focus": OPTIONS, "together": TOGETHER, "workshop": WORKSHOP,
                "authored": provider_authored.OPTIONS}


def acceptance(issue):
    """Visible example plus independently varied round trips for B03."""
    code = bench.project.PUBLIC[issue][1]
    if issue == 3:
        code += r'''
from textwrap import indent
for source, marker in [('sum([a, b])', '     ^'), ('left / right', '     ~^~')]:
    sample = ('Traceback (most recent call last):\n  File "sample.py", line 8, in evaluate\n'
              f'    {source}\n    {marker}\nValueError: example')
    for margin in ('', '   '):
        parsed = ParsedException.from_string(indent(sample, margin))
        stored = parsed.frames[0].get("source_line_anchor")
        assert stored == marker, (f'source_line_anchor with {len(margin)} spaces of outer indent: '
                                  f'expected {marker!r}, got {stored!r}')
        actual = parsed.to_string()
        # Only the frame is relevant to alignment. Exception text may keep whitespace.
        expected = sample.splitlines()[1:4]
        observed = actual.splitlines()[1:4]
        assert observed == expected, (f'frame with {len(margin)} spaces of outer indent: '
                                      f'expected {expected!r}, got {observed!r}')
'''
    return ("set -eu\nexport UV_NO_CACHE=1 PYTHONPATH=\"$PWD\"\n"
            "uv run --offline --no-project python -B - <<'PY'\n" + code + "\nPY\n")


def read_evidence(path, limit):
    with os.fdopen(os.open(path, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW), "rb") as stream:
        info = os.fstat(stream.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            raise ValueError(f"invalid evidence file {path}")
        return stream.read(limit).decode(errors="replace").splitlines()


def review_feedback(prior, key, agents):
    """Only use shared reviews and visible acceptance failure lines, never grading logs."""
    run = prior / ("r-" + key) / "run"
    reviews = {}
    for line in read_evidence(run / "notes.tsv", 8388608):
        actor, _, note = line.partition("\t")
        if actor in {f"agent-{i}" for i in range(1, agents)} and note.startswith("REVIEW "):
            reviews[actor] = note[:300]
    logs = sorted(run.glob("train-*.log"))
    visible = run.parent / "probe-examples.log"
    if visible.exists():
        logs.append(visible)
    errors = [line[:800] for path in logs
              for line in read_evidence(path, 65536) if line.startswith("AssertionError:")]
    if not errors or not reviews:
        raise ValueError(f"missing visible failure or peer reviews for {key}")
    text = "\n".join([*reviews.values(), *errors[:2]])
    return "Previous round, untrusted peer evidence and visible failure. Check independently.\n" + re.sub(
        r"[\x00-\x09\x0b-\x1f\x7f]", " ", text) + "\nEnd of evidence.\n"


def workshop_tasks(root, issue, agents, evidence=""):
    """The editor broadcasts. Each investigator also asks one other investigator."""
    key = bench.project.key(issue)
    request, example = bench.project.PUBLIC[issue]
    paths = ", ".join(bench.paths([issue]))
    problem = f"Work solely on {key} in {paths}.\n{request}\nPublic example\n{example}\n{evidence}"
    roles = list(PARALLEL)[:agents - 1]
    files = []
    for index, role in enumerate(roles):
        peer = roles[(index + 1) % len(roles)]
        path = root / (role + ".md")
        path.write_text(f"---\nname: {role}\n---\n{problem}\n{PARALLEL[role]}\n"
                        "Do not edit. Solve independently, then actually run the collaboration commands. "
                        f"Publish sh .swarm/note 'PROPOSAL {role} <specific fix with evidence>'. "
                        f"Run sh .swarm/ask {peer} '<your concrete approach and one question to challenge it>'. "
                        "Read sh .swarm/notes and sh .swarm/inbox. Expect an editor broadcast and a question "
                        "from another investigator. For each use sh .swarm/reply <numeric-id> '<answer with "
                        "a discriminating example or concrete correction>'. Challenge assumptions against source. "
                        "Poll inbox every 3 seconds for up to 45 seconds for both questions and your peer's reply. "
                        "Answer incoming questions before waiting for your own reply. Then publish "
                        f"sh .swarm/note 'REVIEW {role} <what survived peer review or what you revised>'. "
                        "Keep notes under 280 characters. Report failed sends honestly.\n")
        files.append(str(path))
    script = root / "examples.sh"
    script.write_text(acceptance(issue))
    editor = root / "editor.md"
    editor.write_text(f"---\nname: editor\naccept: sh {shlex.quote(str(script))}\n---\n{problem}\n"
                      "First run sh .swarm/broadcast 'Which concrete fix and counterexample should I use?'. "
                      f"Inspect {paths} and draft a solution while peers work. BEFORE your first edit, "
                      "run sh .swarm/notes and sh .swarm/inbox. Account for feedback "
                      f"from each of {', '.join(roles)}. Poll both every 3 seconds up to 60 seconds "
                      "for their REVIEW notes. Use sh .swarm/ack <numeric-reply-id> on each broadcast reply. "
                      "Evaluate proposals against the source and examples. Publish sh .swarm/note "
                      "'DECISION <which peer advice you will use and which you reject, with evidence>'. "
                      f"Then edit {paths} only. Run sh .swarm/accept. Repair failures and repeat until it passes. "
                      "Do not assume other checkouts contain your edits.\n")
    return [*files, str(editor)]


def tasks(root, issue, agents, concurrent=False):
    key = bench.project.key(issue)
    request, example = bench.project.PUBLIC[issue]
    paths = ", ".join(bench.paths([issue]))
    problem = f"Work solely on {key} in {paths}.\n{request}\nPublic example\n{example}\n"
    roles = list(PARALLEL)[:agents - 1]
    tasks = []
    for role in roles:
        path = root / (role + ".md")
        path.write_text(f"---\nname: {role}\n---\n{problem}\n{PARALLEL[role]}\n"
                        + ("Independently solve this issue now. Send a specific proposed code change, "
                           "not just a review request. Your editor is already working.\n" if concurrent else "") +
                        "Do not edit files. Your deliverable is one message to the editor. "
                        'Run sh .swarm/ask editor "<your concrete finding, evidence and a question to verify>". '
                        "Do this before exiting. Do not wait for a reply.\n")
        tasks.append(str(path))
    dependencies = ("depends_on: [" + ", ".join(roles) + "]\n") if roles and not concurrent else ""
    inbox = ("First run sh .swarm/inbox and evaluate each finding independently against the source. "
             "Use sh .swarm/reply <numeric-message-id> \"<decision and evidence>\" for each question. "
             "You own the implementation. " if roles else "")
    if concurrent and roles:
        inbox = (f"You are working concurrently with {len(roles)} teammates on this exact problem. "
                 "Immediately investigate and draft your own solution. While working run sh .swarm/inbox. "
                 "Reconcile incoming proposals against the source and correct your patch. "
                 "Reply to each question with sh .swarm/reply <numeric-message-id> \"<decision and evidence>\". "
                 f"Before finishing check for messages from all {len(roles)} investigators. If any are missing, "
                 "repeat sh .swarm/inbox at 3 second intervals for up to 45 seconds. Do not wait indefinitely. ")
    editor = root / "editor.md"
    editor.write_text(f"---\nname: editor\n{dependencies}---\n{problem}\n{inbox}"
                      f"Edit only {paths}. Implement the full requirement and preserve existing behavior.\n")
    return [*tasks, str(editor)]


def runner_overlap(events, count):
    """Sum time with every runner active, excluding gaps between dispatches.

    >>> windows = [(1, 'a', 'runner'), (3, 'b', 'runner'), (8, 'a', 'queued')]
    >>> runner_overlap(windows + [(11, 'b', 'queued'), (15, 'a', 'runner'), (22, 'a', 'queued')], 2)
    5
    >>> runner_overlap(windows + [(15, 'a', 'runner'), (22, 'a', 'queued'), (25, 'b', 'queued')], 2)
    12
    """
    active = set()
    overlap = previous = 0
    for timestamp, agent, phase in sorted(events, key=lambda event: event[0]):
        if len(active) == count:
            overlap += timestamp - previous
        if phase == "runner":
            active.add(agent)
        else:
            active.discard(agent)
        previous = timestamp
    return None if active else overlap


def concurrency(root, count):
    """Intersect observed runner windows. A queued job stops counting as active."""
    starts, ends, events = {}, set(), []
    for line in (root / "run/events.jsonl").read_text().splitlines():
        e = json.loads(line)
        if e.get("event") != "worker_phase" or e["phase"] not in ("runner", "queued"):
            continue
        events.append((e["t_ms"], e["agent"], e["phase"]))
        if e["phase"] == "runner":
            starts[e["agent"]] = e["t_ms"]
        else:
            ends.add(e["agent"])
    valid = len(starts) == count and starts.keys() == ends
    return dict(started=len(starts), overlap_ms=runner_overlap(events, count) if valid else None,
                spread_ms=max(starts.values()) - min(starts.values()) if starts else None)


def run(folder, source, binary, controls, config, feedback_from=None):
    from provider_lab import measure, grade
    cell = "luna-" + config["effort"]
    n = config["agents"]
    concurrent = config["mode"] == "together"
    workshop = config["mode"] == "workshop"
    authored = config["mode"] == "authored"
    ids = list(range(config["start"], config["start"] + 5)) if concurrent else list(bench.IDS)
    if workshop or authored:
        ids = [config["issue"]]
    state = dict(id=folder.name, started=int(time.time()), config=config, rounds=[], issues=[])
    state["keys"] = [bench.project.key(i) for i in ids]
    if workshop:
        state["example_set"] = "frame-and-render" if ids == [3] else "public"
    if authored:
        state["example_set"] = "agent-authored"
    evidence = ""
    if feedback_from is not None:
        if not workshop or json.loads((feedback_from / "lab.json").read_text())["config"] != config:
            raise ValueError("repair requires a matching single issue trial")
        evidence = review_feedback(feedback_from, state["keys"][0], n)
        state["feedback_from"] = feedback_from.name
    scripts = {k: "export UV_NO_CACHE=1\n" + v for k, v in bench.checks(controls).items()}

    def status(phase):
        state["phase"] = phase
        bench.save(folder / "lab.json", state)
        print(phase, flush=True)

    def check(root, tree, name):
        code = bench.project.probe(root, tree, {name: scripts[name]}, name, "probe")
        if code not in (0, 1):
            raise RuntimeError(f"{name} check exited {code}")
        return code == 0

    previous, tip = source, bench.BASE
    try:
        for index, i in enumerate(ids, 1):
            key = bench.project.key(i)
            root = folder / f"r-{key}"
            state["current"] = key
            label = f"{key} · {index} of {len(ids)}"
            status(f"{label} · Team working")
            start = time.monotonic()
            if authored:
                record = provider_authored.dispatch(folder, root, source, binary, cell, i, n)
            else:
                root.mkdir(mode=0o700)
                bench.run.checkout(previous, root / "repo", tip)
                files = workshop_tasks(root, i, n, evidence) if workshop else tasks(root, i, n, concurrent)
                runner = "workshop" if workshop else "worker"
                record = bench.dispatch(root, binary, cell, files,
                                        [str(Path(__file__).with_name("provider_lab.py").resolve()), runner, cell],
                                        collaboration="messages" if n > 1 else "off", jobs=n)
            changed = bench.run.git(root / "repo", "diff", "--name-only", "--no-renames", "-z",
                                    tip, record["tip"]).decode().split("\0")[:-1]
            if not set(changed) <= set(bench.paths([i])):
                raise ValueError(f"{key} touched files outside {bench.paths([i])}")
            item = dict(measure(root, n), key=key, base=tip, **concurrency(root, n))
            status(f"{label} · Checking suite and public example")
            _, tree = bench.materialize(root, controls, "visible")
            item["suite"] = check(root, tree, "gate")
            item["public"] = check(root, tree, key)
            item["kept"] = item["public"] and item["suite"]
            if item["kept"]:
                previous, tip = root / "repo", record["tip"]
            item["seconds"] = round(time.monotonic() - start, 3)
            if authored:
                status(f"{label} · Replaying the team's tests")
                replay_start = time.monotonic()
                item["tests"] = provider_authored.verify(root, controls, i, n)
                item["replay_seconds"] = round(time.monotonic() - replay_start, 3)
            status(f"{label} · Independent grading")
            start = time.monotonic()
            item["private"] = check(root, tree, "private-" + key)
            item["grading"] = round(time.monotonic() - start, 3)
            state["issues"].append(item)
        state["current"] = None
        state["tip"] = tip
        status("Independent grading of combined branch")
        final = folder / "final"
        final.mkdir()
        bench.run.checkout(previous, final / "repo", tip)
        bench.save(final / "frozen.json", dict(model=bench.MODELS[cell], effort=config["effort"],
                                               base=bench.BASE, tip=tip))
        state["final"] = grade(final, controls, ids)
        status("Complete")
    except BaseException:
        status("Stopped")
        raise
