"""Show what each agent in a `swarm run` directory did, step by step.

  trace.py <run-dir>              one summary line per agent
  trace.py <run-dir> agent-4      that agent's full timeline

Reads the Claude Code session transcript that each agent.log (and repair.log)
names, so it works for runs made with haiku.sh on this machine.
"""
import json
import pathlib
import sys
from datetime import datetime

PROJECTS = pathlib.Path.home() / ".claude" / "projects"


def transcript(log):
    """The transcript entries for the session a runner log reports, if found."""
    try:
        session = json.loads(log.read_text().strip().splitlines()[-1])["session_id"]
    except (ValueError, IndexError, KeyError, TypeError, OSError):
        return None, []
    for path in PROJECTS.glob(f"*/{session}.jsonl"):
        return session, [json.loads(line) for line in path.read_text().splitlines() if line]
    return session, []


def brief(tool, given):
    if tool == "Bash":
        return given.get("command", "")
    if tool in ("Read", "Edit", "Write"):
        return pathlib.Path(given.get("file_path", "")).name
    return json.dumps(given)


def steps(entries):
    """(seconds from start, tool, input, outcome, output) for each tool call."""
    calls, order, start = {}, [], None
    for entry in entries:
        stamp = entry.get("timestamp")
        when = datetime.fromisoformat(stamp.replace("Z", "+00:00")) if stamp else None
        start = start or when
        content = (entry.get("message") or {}).get("content")
        if entry.get("type") not in ("assistant", "user") or not isinstance(content, list):
            continue
        for block in content:
            if block.get("type") == "tool_use" and block["id"] in calls:
                continue
            if block.get("type") == "tool_use":
                offset = (when - start).total_seconds() if when and start else 0.0
                calls[block["id"]] = [offset, block["name"],
                                      brief(block["name"], block.get("input") or {}), "ok", ""]
                order.append(block["id"])
            elif block.get("type") == "tool_result" and block.get("tool_use_id") in calls:
                text = block.get("content")
                if isinstance(text, list):
                    text = " ".join(part.get("text", "") for part in text if isinstance(part, dict))
                text = str(text or "")
                call = calls[block["tool_use_id"]]
                call[4] = text
                if block.get("is_error"):
                    denied = "permission" in text.lower() or "requires approval" in text.lower()
                    call[3] = "DENIED" if denied else "ERROR"
    return [calls[identifier] for identifier in order]


def land_result(output):
    for word, label in [("LANDED", "landed"), ("already landed", "done"),
                        ("conflict with yours", "conflict"), ("markers remain", "markers"),
                        ("they failed", "tests failed"), ("Stop here", "gave up")]:
        if word in output:
            return label
    return "?"


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    run = pathlib.Path(sys.argv[1])
    wanted = sys.argv[2] if len(sys.argv) > 2 else None
    for log in sorted([*run.glob("agent-*/agent.log"), *run.glob("agent-*/repair.log"),
                       *run.glob("tournament/fuse-*/fuse-runner.log")]):
        name = f"{log.parent.name}{' repair' if log.name == 'repair.log' else ''}"
        if wanted and log.parent.name != wanted:
            continue
        session, entries = transcript(log)
        trail = steps(entries)
        if not trail:
            print(f"{name}: no transcript for session {session}")
            continue
        if wanted:
            print(f"# {name}, session {session}")
            for offset, tool, given, outcome, output in trail:
                mark = "" if outcome == "ok" else f" [{outcome}]"
                given = given.replace(f"cd {log.parent / 'tree'} && ", "")
                print(f"{offset:6.1f}s {tool}{mark}: {' '.join(given.split())[:150]}")
                if outcome != "ok" or ".swarm/land" in given:
                    print(f"          -> {' '.join(output.split())[:220]}")
            continue
        tools = {}
        for _, tool, _, _, _ in trail:
            tools[tool] = tools.get(tool, 0) + 1
        lands = [land_result(output) for _, tool, given, outcome, output in trail
                 if tool == "Bash" and ".swarm/land" in given and outcome != "DENIED"]
        denied = sum(outcome == "DENIED" for *_, outcome, _ in trail)
        errors = sum(outcome == "ERROR" for *_, outcome, _ in trail)
        counts = " ".join(f"{tool}={count}" for tool, count in sorted(tools.items()))
        print(f"{name}: {len(trail)} calls over {trail[-1][0]:.0f}s ({counts}); "
              f"denied {denied}, errors {errors}"
              + (f"; land attempts: {', '.join(lands)}" if lands else ""))


if __name__ == "__main__":
    main()
