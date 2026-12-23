"""Protect comparisons that depend on behavior retired after Swarmspace 0.3.0."""

import os
import re
import subprocess
import tempfile


RETIRED_FLAGS = {"--batch", "--shard-queue", "--notes", "--hedge",
                 "--hedge-stall", "--rescue-runner"}


def retired_flags(flags):
    return sorted({flag.split("=", 1)[0] for flag in flags} & RETIRED_FLAGS)


def require_030(binary, reason):
    """Fail before a historical comparison starts unless its binary is 0.3.0."""
    message = f"{reason} is historical-only and requires swarm 0.3.0; supplied binary: {binary}"
    try:
        with tempfile.TemporaryDirectory(prefix="swarm-bench-version-") as home:
            env = dict(os.environ, SWARM_HOME=home)
            result = subprocess.run([str(binary), "--version"], capture_output=True,
                                    text=True, timeout=5, env=env)
    except (OSError, subprocess.TimeoutExpired) as error:
        raise SystemExit(f"{message} (version check failed: {error})") from error
    version = result.stdout.strip()
    if result.returncode or not re.fullmatch(r"swarm 0\.3\.0(?: \([^\r\n]*\))?", version):
        raise SystemExit(f"{message} (reported {version or 'no version'!r})")
