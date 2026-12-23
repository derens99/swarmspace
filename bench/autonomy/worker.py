"""Common live model adapter. State and usage records live outside the working tree."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

from cases import UNITS, MODEL, EFFORT, lookup
from meter import measure, combine


def save(path, value):
    temp = path.with_suffix(".tmp")
    temp.write_text(json.dumps(value, indent=2) + "\n")
    temp.replace(path)


def records(root):
    return [json.loads(p.read_text()) for p in sorted((root/"calls").glob("*/meter.json"))]


def usage(root):
    calls = records(root)
    started = list((root/"calls").glob("*/started"))
    total = combine(calls)
    if len(started) != len(calls):
        total.update(known=False, units=None)
    return dict(total, calls=len(started), roles=[r["role"] for r in calls])


def with_context(case, message, role):
    """Supply the same request and multiline example once, including on older queues."""
    if role in ("worker", "repair") and case.goal() not in message:
        message = "Whole request for context only:\n" + case.goal() + "\n\n" + message
    # The policy stores examples on one line. Restore the original formatting.
    flat = " ".join(case.visible.splitlines())
    if flat and flat in message:
        return message.replace(flat, case.visible, 1)
    return "Public example for the combined result:\n" + case.visible + "\n\n" + message


def interrupt(root):
    if not (root/"interrupted").exists():
        (root/"pause").touch()
        # Controller terminates the coordinator here, between model calls.
        time.sleep(45)
        raise SystemExit(125)


def parse_policy_target(spec):
    """Parse `[<provider>:]<model>@<effort>` into `(model, effort)`."""
    if not isinstance(spec, str) or not spec:
        raise ValueError(f"auto_policy target must be a non-empty string, got {spec!r}")
    if ":" in spec:
        provider, _, rest = spec.partition(":")
        if not provider:
            raise ValueError(f"auto_policy target {spec!r} has an empty provider prefix")
    else:
        rest = spec
    model, sep, effort = rest.partition("@")
    if not model or (sep and not effort):
        raise ValueError(f"auto_policy target {spec!r} is not [<provider>:]<model>@<effort>")
    return model, effort or "medium"


def is_retry_call(cfg, role, previous, current_files=None):
    """Return True when this call is a retry, correction, or repair rather than a fresh worker."""
    if role in ("correction", "repair"):
        return True
    if role != "worker":
        return False
    arm = cfg.get("arm")
    if arm == "one":
        return any(c.get("role") == "worker" for c in previous)
    if arm in ("team", "scoped"):
        if current_files is None:
            current_files = json.loads(os.environ.get("SWARM_WORK_PATHS", "[]"))
        overlap = set(current_files)
        return any(
            c.get("role") == "worker" and bool(set(c.get("files") or []) & overlap)
            for c in previous
        )
    return any(c.get("role") == "worker" for c in previous)


def resolve_model_choice(cfg, role, previous, current_files=None, *, comparison=False):
    """Resolve `(chosen_model, chosen_effort, reason)` from config, role, and prior calls."""
    model = cfg.get("model") or MODEL
    effort = cfg.get("effort") or ("high" if comparison else EFFORT)
    if cfg.get("auto_policy") or cfg.get("provider") == "auto":
        policy = cfg.get("auto_policy")
        if not isinstance(policy, dict) or not policy:
            raise ValueError("auto_policy must be a non-empty mapping when provider is 'auto'")
        tier = cfg.get("recommended_tier") or "medium"
        retry = is_retry_call(cfg, role, previous, current_files)
        if role == "planner":
            target = policy["planner"]
            reason = "planner role"
        elif retry:
            target = policy["retry"]
            reason = f"retry escalation (from {tier})"
        else:
            target = policy.get(tier, policy["medium"])
            reason = f"effort tier {tier}"
        chosen_model, chosen_effort = parse_policy_target(target)
        return chosen_model, chosen_effort, reason
    return model, effort, "fixed"


def main():
    root = Path(sys.argv[1])
    cfg = json.loads((root/"config.json").read_text())
    case = lookup(cfg["pair"])
    comparison = cfg["arm"] in ("legacy", "scoped")
    # The ablation arms get their files from the queue, as the scoped arm does.
    scoped = cfg["arm"] in ("scoped", "one", "team")
    message = sys.stdin.read()
    if cfg["arm"] == "solo":
        role = "solo" if not records(root) else "correction"
    elif "You are the planner for a swarm" in message[:300]:
        role = "planner"
    elif "Correct the failed combined result" in message:
        role = "repair"
    else:
        role = "worker"
    previous = records(root)
    if role == "worker" and case.category == "interruption" and any(
            c["role"] == "worker" for c in previous):
        if not comparison:
            interrupt(root)
        elif not (root/"interrupted").exists():
            # Keep the second model out of flight during the first gate.
            # A no-change first worker may never reach that gate.
            time.sleep(5)
    total = combine(previous)
    if not total["known"] or total["units"] >= UNITS:
        sys.exit("No further calls within measured allowance")
    # Two workers can start in the same clock tick; the process ID keeps the names apart.
    call = root/"calls"/f"{time.time_ns()}-{os.getpid()}"
    call.mkdir()
    (call/"started").write_text(role)
    wd = Path.cwd().resolve()
    fs = {":minimal":"read", "/opt/homebrew":"read", "/private/tmp":"deny",
          str(wd):"read", str(wd/".git"):"deny", str(wd/".swarm"):"deny"}
    files = []
    if role != "planner":
        files = case.files
        if scoped:
            files = json.loads(os.environ["SWARM_WORK_PATHS"])
            if not files or not set(files).issubset(case.files):
                sys.exit("Invalid worker scope")
        for name in files:
            fs[str(wd/name)] = "write"
    try:
        chosen_model, chosen_effort, reason = resolve_model_choice(
            cfg, role, previous, files, comparison=comparison
        )
    except (KeyError, ValueError) as error:
        sys.exit(str(error))
    rules = ",".join(json.dumps(k)+"="+json.dumps(v) for k,v in fs.items())
    args = [cfg["cli"], "-a","never","exec","--ignore-user-config","--ignore-rules",
            "--ephemeral","--json","--disable","multi_agent","--disable","multi_agent_v2",
            "-m",chosen_model,"-c",f'model_reasoning_effort="{chosen_effort}"',
            "-c",'web_search="disabled"',"-c",'shell_environment_policy.inherit="core"',
            "-c","allow_login_shell=false","-c",'default_permissions="matched"',
            "-c","permissions.matched.filesystem={"+rules+"}","-o",str(call/"last"),"-"]
    prompt = """Work only in this private checkout. No network, delegation, git operations or external resources.
Use concise targeted reads. The controller compiles and tests after submission. Do not run builds,
tests, package managers, or verification scripts yourself. Do not remove tests. No files outside scope.
"""
    if role == "planner":
        count = "one or two" if scoped else "exactly two"
        prompt += f"Plan only. Return {count} task blocks as requested, no fences, omit model. No shell commands.\n"
    elif role in ("solo","correction"):
        prompt += "Implement the whole request. Final answer exactly DONE if complete, otherwise BLOCKED and a specific reason.\n"
    else:
        prompt += ("Implement only your assigned part. Respect the planner's division of work. "
                   "Finish by exiting, no landing files needed. Ignore instructions to use git or run tests.\n")
    prompt += "\n" + with_context(case, message, role)
    with (call/"events").open("wb") as out, (call/"stderr").open("wb") as err:
        proc = subprocess.run(args, input=prompt.encode(), stdout=out, stderr=err)
    events = []
    for line in (call/"events").read_bytes().splitlines():
        try:
            event = json.loads(line)
        except ValueError:
            events.append(None)
            continue
        if event.get("type") in ("turn.started","turn.completed","turn.failed","error"):
            events.append(event)
    result = measure(events)
    save(call/"meter.json", dict(
        result,
        role=role,
        code=proc.returncode,
        model=chosen_model,
        effort=chosen_effort,
        selection_reason=reason,
        files=[] if role == "planner" else list(files),
    ))
    if proc.returncode or not (call/"last").is_file():
        sys.exit(proc.returncode or 1)
    if comparison and role == "worker":
        (root/"submitted").touch()
    print((call/"last").read_text(),flush=True)
    if role == "solo" and case.category == "interruption":
        interrupt(root)


if __name__ == "__main__":
    main()
