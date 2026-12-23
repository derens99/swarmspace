"""Replay the previous missed graph defect without revealing the failure to any runner."""
import os
from pathlib import Path
import sys

from compare import parse_cell, run
from retry import SCRIPT, patch


def main(dest, binary):
    os.umask(0o077)
    folder = Path(dest).resolve()
    folder.mkdir(mode=0o700, parents=True)
    harness, wrapper = run.snapshot_harness(folder)
    runner = harness / "model_matrix/replay_candidate.py"
    runner.write_text(SCRIPT)
    key = "W3"
    goal = run.LIVE_GOALS[key]
    run.save_json(folder / "patch.json", patch(key))
    # The original submission is already combined. Replay it through one
    # scoped worker, then let the independent sessions and any repair run live.
    binary = Path(binary).resolve()
    row = run.run_autonomy_trial(
        folder, parse_cell("codex:gpt-6-luna@medium"), key, 1, "one", goal, run.REPO_ROOT,
        run.LIVE_BASES[goal.source], binary, runner, wrapper, os.environ["CODEX_APP_RUNTIME_CLI_PATH"],
        {}, recommended_tier="medium", dry_run=False, rehearse=None, mutation_budget=8,
        mutation_min_kill=80, skip_mutation=True, auto_route=True, independent_review=True)
    assert (Path(row["root"]) / "injected").exists()
    run.save_json(folder / "rows.json", [dict(row, variant="prior W3", binary=run.digest(binary))])


if __name__ == "__main__":
    main(*sys.argv[1:])
