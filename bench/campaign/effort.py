"""Paired solo and queue trials with fixed first-pass and recovery models."""

import hashlib
import subprocess
import sys
from types import SimpleNamespace

from report import correct
from scale import SCALE
from trials import TIMEOUT, trial
from workload import HELPER, SWARM

LUNA = "gpt-6-luna"
TERRA = "gpt-6.1-terra"
POLICIES = {
    "luna-high": ((LUNA, "high"), (LUNA, "high")),
    "terra-low": ((TERRA, "low"), (TERRA, "low")),
    "terra-medium": ((TERRA, "medium"), (TERRA, "medium")),
    "hybrid": ((LUNA, "high"), (TERRA, "high")),
}
# Standard Codex credits per million fresh input, cached input and output.
CREDITS = {LUNA: (2.5, 0.25, 12.5), TERRA: (25, 1.25, 125)}


def schedule(names, rounds):
    policies = list(POLICIES)
    for r in range(1, rounds + 1):
        for j, name in enumerate(names):
            offset = (r - 1 + j * 2) % len(policies)
            for policy in policies[offset:] + policies[:offset]:
                arms = ("solo", "swarm")
                if (r - 1 + j + policies.index(policy)) % 2:
                    arms = arms[::-1]
                for arm in arms:
                    yield r, name, policy, arm


def compare(root, output, references, rounds, save):
    plan = list(schedule(references, rounds))
    save(output / "plan.json", {
        "plan": plan, "policies": POLICIES, "credits_per_million": CREDITS,
        "references": references, "timeout_s": TIMEOUT,
        "issues": {n: [i.name for i in SCALE[n].issues] for n in references},
        "swarm_sha256": hashlib.sha256(SWARM.read_bytes()).hexdigest(),
        "helper_sha256": hashlib.sha256(HELPER.read_bytes()).hexdigest(),
        "python": sys.version.split()[0],
        "codex": subprocess.check_output(["codex", "--version"], text=True).strip(),
    })
    for r, name, policy, arm in plan:
        work = output / f"{r}-{name}-{policy}-{arm}"
        print(work.name, flush=True)
        first, retry = POLICIES[policy]
        args = SimpleNamespace(mode="live", model=first[0], effort=first[1])
        result = trial(root, name, arm, SCALE[name], work, args, retry=retry)
        result.update(policy=policy, round=r)
        for call in result["calls"]:
            call["model"], call["effort"] = POLICIES[policy][call["attempt"] - 1]
        save(work / "result.json", result)
        print(correct(result), "correct in", round(result["total_s"], 2), "seconds,",
              len(result["calls"]), "calls", flush=True)
        if not result["calls"] or any(c["usage"] is None for c in result["calls"]):
            sys.exit(f"Missing usage in {work}. Inspect runner logs before continuing.")
