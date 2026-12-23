"""Verify checkout-only acceptance and isolation before spending credits."""

import json
import os
import shlex
import sys
import tempfile
from pathlib import Path

from worker import permissions
from workload import SWARM, WRAPPER, call, checkout, helper, prepare, python_command


def check_worker(root, name, project):
    with tempfile.TemporaryDirectory(dir=root, prefix="worker-check-") as tmp:
        folder = Path(tmp)
        repo = folder / "source"
        prepare(root / "upstream" / name, repo, project)
        marker = folder / "private"
        marker.write_text("outside checkout")
        task = folder / "probe.md"
        check = (
            python_command()
            + """ -c 'import pytest, pathlib; assert pathlib.Path("probe.txt").is_file()'"""
        )
        task.write_text(f"---\naccept: {check}\n---\nCheck worker permissions.\n")
        run = folder / "queue"
        command = [
            SWARM,
            "run",
            repo,
            "probe",
            run,
            "true",
            "--gate-wrapper",
            WRAPPER,
            *(["--no-sandbox"] if sys.platform == "darwin" else []),
            "--no-auto-merge",
            "--timeout",
            "30",
            task,
            "--",
            "uv",
            "run",
            "--offline",
            "--no-project",
            "--no-cache",
            "--python",
            sys.executable,
            "python",
            "-B",
            Path(__file__).resolve(),
            marker,
        ]
        tree = checkout(repo, folder / "baseline")
        helper("accept", tree, check)
        code, data = call(command[command.index("--") + 1 :], cwd=tree)
        if code or b"ACCEPT OK" not in data:
            raise RuntimeError(f"baseline sandbox preflight failed in {folder}: {data[-800:]!r}")
        code, data = call(command)
        if code:
            raise RuntimeError(f"Codex sandbox preflight failed in {folder}: {data[-800:]!r}")
        summary = json.loads((run / "summary.json").read_text())
        if summary["landed"] != 1 or not summary["accept_preflight_runs"] or not summary["accept_runs"]:
            raise RuntimeError(f"missing worker or coordinator acceptance in {run}")


if __name__ == "__main__":
    # Same permission profile as live exec. No model call or network needed.
    tree = Path.cwd().resolve()
    script = (
        f"if cat {shlex.quote(sys.argv[1])} >/dev/null 2>&1; then exit 9; fi\n"
        "echo ready > probe.txt && sh .swarm/accept"
    )
    os.execvp(
        "codex", ["codex", "sandbox", "-c", permissions(tree), "-P", "campaign", "--", "sh", "-c", script]
    )
