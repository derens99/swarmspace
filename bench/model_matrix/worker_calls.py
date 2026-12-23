"""Meter files for workers confined to their own Swarmspace workspace."""
import json
import os
from pathlib import Path
import re
import stat


def calls_path(root, cfg, role):
    if cfg["pair"] != "P1" or role not in ("worker", "repair"):
        return root / "calls"
    # TMPDIR itself is discarded after the worker exits.
    tmp = Path(os.environ["TMPDIR"])
    rel = tmp.relative_to(root / "home/goals")
    if not re.fullmatch(r"goal-[0-9-]+/(run|run-resume|repair)/agent-[0-9]+/tmp", str(rel)):
        raise ValueError(f"expected a private Swarmspace worker TMPDIR, got {tmp}")
    return tmp.parent / "matrix-calls"


def _read_meter(parent):
    fd = os.open("meter.json", os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=parent)
    with os.fdopen(fd, "rb") as stream:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
            return None
        data = stream.read(65537)
        if len(data) > 65536:
            return None
        record = json.loads(data)
    if not isinstance(record, dict) or record.get("role") not in ("worker", "repair"):
        return None
    if not isinstance(record.get("files"), list) or not all(isinstance(f, str) for f in record["files"]):
        return None
    return record


def worker_meters(root):
    """Never follow a worker link. An incomplete call makes total usage unknown."""
    levels = ["home", "goals", "goal-[0-9-]+", "run|run-resume|repair",
              "agent-[0-9]+", "matrix-calls", "[0-9]+-[0-9]+"]
    for path, dirs, _, parent in os.fwalk(root, follow_symlinks=False):
        depth = len(Path(path).relative_to(root).parts)
        if depth < len(levels):
            dirs[:] = sorted(d for d in dirs if re.fullmatch(levels[depth], d))
            continue
        dirs.clear()
        try:
            yield _read_meter(parent)
        except (OSError, ValueError, RecursionError):
            yield None
