#!/usr/bin/env python3
"""Compare no assists, shared notes, and notes plus two optional follow-ups."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
import shutil
import subprocess

if __package__:
    from . import collaboration as bench
else:
    import collaboration as bench


SETTINGS = {key: bench.ARMS[key] for key in ("off", "notes", "dynamic")}
CASES = ["discovery", "prerequisite"]


def command_info(command: str) -> dict:
    found = shutil.which(command)
    info = {"command": command, "available": bool(found), "path": found, "version": None}
    if found:
        try:
            proc = subprocess.run([found, "--version"], capture_output=True, text=True,
                                  errors="replace", timeout=3)
        except subprocess.TimeoutExpired:
            info["error"] = "version probe timed out after 3 seconds"
        except OSError as error:
            info["error"] = str(error)
        else:
            if proc.returncode:
                info["error"] = f"version probe exited {proc.returncode}"
            else:
                info["version"] = (proc.stdout or proc.stderr).strip()[:300]
    return info


def diagnose(swarm: str) -> dict:
    return {"swarm": command_info(swarm), "uv": command_info("uv"),
            "claude": command_info("claude"), "codex": command_info("codex"),
            "permissions": {"real_runner_opt_in": "--runner-command explicitly supplied",
                            "default_runner": "scripted; no paid provider"}}


def self_test() -> None:
    files = {"left": {"key": "stable_code"}, "right": {"ready": True}}
    assert not all(bench.score("prerequisite", files).values())
    files["lookup"] = {"stable_code": "ready"}
    assert all(bench.score("prerequisite", files).values())
    assert SETTINGS["dynamic"] == [*SETTINGS["notes"], "--max-spawn", "2"]
    assert command_info("definitely-no-such-command")["available"] is False
    print("coordination pilot self-test: ok")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--self-test", action="store_true")
    parser.add_argument("--swarm-bin", default="swarm")
    parser.add_argument("--runner-command", help="explicitly opt in to a real runner command")
    parser.add_argument("--jobs", type=int, default=2)
    parser.add_argument("--output", type=Path, default=Path("coordination-pilot.json"))
    parser.set_defaults(reps=1, worker_timeout=45, trial_timeout=120, max_cost_usd=None)
    args = parser.parse_args()
    if args.self_test:
        self_test()
        return
    if args.jobs < 1:
        parser.error("--jobs must be positive")
    swarm = shutil.which(args.swarm_bin)
    if swarm is None:
        parser.error(f"--swarm-bin must name an executable: {args.swarm_bin}")
    swarm = str(Path(swarm).resolve())
    report = bench.run_experiment(args, swarm, CASES, SETTINGS)
    report["diagnostics"] = diagnose(swarm)
    report["strict_spawn_cap"] = 2
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(json.dumps(report, indent=2, allow_nan=False) + "\n")
    print(args.output)


if __name__ == "__main__":
    main()
