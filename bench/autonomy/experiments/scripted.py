"""Stand in for the model: play each role from a fixture goal's solution or a reference patch.

Same contract as worker.py: the prompt arrives on stdin, the working directory
is the checkout, and every call leaves a usage record under <root>/calls. The
usage is synthetic and the same for every call.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from goals import ALL
from meter import measure
from worker import records, save

# One fixed, valid turn: 10*1000 + 50*100 = 15,000 weighted units.
TURN = [{"type": "turn.started"},
        {"type": "turn.completed",
         "usage": {"input_tokens": 1000, "cached_input_tokens": 0, "output_tokens": 100}}]


def main():
    root = Path(sys.argv[1])
    cfg = json.loads((root/"config.json").read_text())
    goal = ALL[cfg["pair"]]
    message = sys.stdin.read()
    previous = records(root)
    if cfg["arm"] == "solo":
        role = "solo" if not previous else "correction"
    elif "You are the planner for a swarm" in message[:300]:
        role = "planner"
    elif "Correct the failed combined result" in message:
        role = "repair"
    else:
        role = "worker"
    # Two workers can start in the same clock tick; the process ID keeps the names apart.
    call = root/"calls"/f"{time.time_ns()}-{os.getpid()}"
    call.mkdir()
    (call/"started").write_text(role)

    if role == "planner":
        for index, group in enumerate(goal.groups, 1):
            print(f"=== TASK: part-{index} ===")
            print(f"Write part {index}.")
            print("Target files:")
            for name in group:
                print(f"- {name}")
    else:
        files = list(goal.files)
        if cfg["arm"] != "solo" and os.environ.get("SWARM_WORK_PATHS"):
            files = json.loads(os.environ["SWARM_WORK_PATHS"])
        # A first attempt gets the stumble files wrong; any later call is right.
        first = role in ("solo", "worker") and not any(
            r["role"] in ("solo", "worker") and set(r.get("files", [])) & set(files)
            for r in previous)
        if cfg.get("references"):
            # A rehearsal of a live goal: apply this worker's share of the reference.
            patch = Path(cfg["references"])/(cfg["pair"] + ".patch")
            apply = ["git", "apply", *(f"--include={name}" for name in files)]
            if subprocess.run([*apply, str(patch)], capture_output=True).returncode:
                # A later call finds its share already in the tree. Anything else is an error.
                subprocess.run([*apply, "--reverse", "--check", str(patch)], check=True)
        for name in files if not cfg.get("references") else []:
            text = goal.solution[name]
            if first and name in goal.stumble:
                text = "wrong\n"
            Path(name).write_text(text)
        print("DONE")
    save(call/"meter.json", dict(measure(TURN), role=role, code=0,
                                 files=[] if role == "planner" else files))


if __name__ == "__main__":
    main()
