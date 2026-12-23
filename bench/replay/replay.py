#!/usr/bin/env python3
"""Replay real commits as concurrent tasks and compare workspace setups."""

import argparse
import concurrent.futures as cf
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import sys
import time


SETUPS = ("cold", "warm", "warm-sccache", "apfs", "overlay", "shared")


def command(args, *, cwd=None, env=None, data=None, check=True):
    result = subprocess.run(args, cwd=cwd, env=env, input=data, capture_output=True)
    if check and result.returncode:
        detail = (result.stdout + result.stderr).decode(errors="replace")[-2000:]
        raise RuntimeError(f"{args!r} failed ({result.returncode}):\n{detail}")
    return result


def git(cwd, *args, **kwargs):
    return command(["git", *args], cwd=cwd, **kwargs).stdout.decode().strip()


def tree_bytes(path):
    """Allocated blocks reported for the tree. Shared extents can count twice."""
    total = 0
    for root, dirs, files in os.walk(path):
        dirs[:] = [d for d in dirs if not os.path.ismount(os.path.join(root, d))]
        for name in files + dirs:
            total += os.lstat(os.path.join(root, name)).st_blocks * 512
    return total


def timed(cmd, cwd, env, log_path):
    """Measure the command and its reaped children, excluding external daemons."""
    start = time.monotonic()
    with log_path.open("wb") as log:
        process = subprocess.Popen(["bash", "-c", cmd], cwd=cwd, env=env,
                                   stdout=log, stderr=subprocess.STDOUT)
        _, status, usage = os.wait4(process.pid, 0)
        process.returncode = os.waitstatus_to_exitcode(status)
    return {"rc": process.returncode, "wall_s": time.monotonic() - start,
            "command_cpu_s": usage.ru_utime + usage.ru_stime}


def private_temp(env, directory):
    directory.mkdir(parents=True, exist_ok=True)
    path = str(directory)
    return dict(env, TMPDIR=path, TMP=path, TEMP=path)


def signature(log_path, rc, pattern):
    r"""Hash the exit status and complete matches, ignoring match order.

    >>> from unittest.mock import Mock
    >>> def records(text):
    ...     log = Mock()
    ...     log.read_text.return_value = text
    ...     return signature(log, 0, re.compile(r'\w+(?:\n\w+)*'))
    >>> original = records('aa\nbb\n\ncc')
    >>> original == records('cc\n\naa\nbb')
    True
    >>> original != records('aa\n\nbb\ncc')
    True
    """
    matches = sorted(m.group(0) for m in pattern.finditer(
        log_path.read_text(errors="replace")))
    digest = hashlib.sha256(json.dumps([rc, matches]).encode()).hexdigest()
    return digest[:12], len(matches)


def pick_commits(src, base_tree, base, want, paths):
    revs = git(src, "rev-list", "--reverse", "--no-merges", f"{base}..HEAD", "--",
               *paths).splitlines()
    picked, skipped = [], 0
    for rev in revs:
        if len(picked) == want:
            break
        patch = command(["git", "diff", "--binary", f"{rev}^", rev], cwd=src).stdout
        checked = command(["git", "apply", "--check", "-"], cwd=base_tree, data=patch,
                          check=False)
        if checked.returncode == 0 and patch:
            picked.append((rev, patch))
        else:
            skipped += 1
    return picked, skipped


def history_conflicts(src, tree, base, commits, log):
    git(src, "worktree", "add", "-q", "--detach", str(tree), base)
    rows = []
    with log.open("wb") as output:
        for rev, patch in commits:
            applied = command(["git", "apply", "--3way", "--index", "-"],
                              cwd=tree, data=patch, check=False)
            output.write(f"{rev}\n".encode() + applied.stderr)
            if applied.returncode:
                status = "conflict" if git(tree, "ls-files", "-u") else "apply_failed"
                git(tree, "reset", "--hard", "HEAD")
            elif command(["git", "diff", "--cached", "--quiet"], cwd=tree,
                         check=False).returncode == 0:
                status = "already_applied"
            else:
                git(tree, "-c", "user.name=Replay", "-c", "user.email=replay@localhost",
                    "-c", "core.hooksPath=/dev/null", "-c", "commit.gpgsign=false",
                    "commit", "-qm", f"Replay {rev}")
                status = "applied"
            rows.append({"commit": rev, "outcome": status})
    return rows


@contextmanager
def compiler_cache(base_env, scratch):
    binary = shutil.which("sccache")
    if not binary:
        raise RuntimeError("warm-sccache needs sccache on PATH")
    # Use a separate local daemon and cache from any existing sccache session.
    with socket.socket() as port:
        port.bind(("127.0.0.1", 0))
        server_port = str(port.getsockname()[1])
    conf = scratch / "sccache.toml"
    conf.write_text("")
    env = {key: value for key, value in base_env.items() if not key.startswith("SCCACHE_")}
    env.update(RUSTC_WRAPPER=binary, CARGO_INCREMENTAL="0",
               SCCACHE_DIR=str(scratch / "sccache"), SCCACHE_CONF=str(conf),
               SCCACHE_SERVER_PORT=server_port, SCCACHE_IDLE_TIMEOUT="0")
    command([binary, "--start-server"], env=env)
    try:
        yield binary, env
    finally:
        command([binary, "--stop-server"], env=env)


def replay(args, work, scratch, logs):
    src = scratch / "src"
    command(["git", "clone", "-q", "--no-checkout", "--", str(args.repo.resolve()), str(src)])
    base = git(src, "rev-parse", "--verify", "--end-of-options", f"{args.base}^{{commit}}")
    base_tree = scratch / "base"
    git(src, "worktree", "add", "-q", "--detach", str(base_tree), base)
    commits, skipped = pick_commits(src, base_tree, base, args.agents, args.paths)
    if not commits:
        raise RuntimeError("no commit after the base applies independently to it")
    print(f"Agents: {len(commits)} patches, {skipped} skipped", flush=True)

    env = dict(os.environ)
    for key in ("RUSTC_WRAPPER", "RUSTC_WORKSPACE_WRAPPER", args.shared_env):
        env.pop(key, None)
    count = len(commits)
    jobs = args.jobs or count
    pattern = re.compile(args.result_regex)
    history = history_conflicts(src, scratch / "history", base, commits, logs / "history.log")
    snapshot = scratch / "snapshot"
    prep = None
    if {"apfs", "overlay", "shared"}.intersection(args.setups):
        if {"apfs", "overlay"}.intersection(args.setups):
            snapshot.mkdir()
            # Use the exact tracked tree, including files marked export-ignore.
            git(base_tree, "checkout-index", "--all", "--force", f"--prefix={snapshot}/")
            seed = snapshot
        else:
            seed = base_tree
        seed_env = private_temp(env, scratch / "temp/base")
        prep = timed(args.test_cmd, seed, seed_env, logs / "base.log")
        if prep["rc"] != 0:
            raise RuntimeError(f"pre-built snapshot failed tests: {logs / 'base.log'}")
        prep["tree_mb"] = tree_bytes(seed) / 1e6

    def run_setup(setup, build_env, cache=None):
        root = scratch / setup
        root.mkdir()
        shared = scratch / "shared-build"
        cache_root = scratch / "sccache"
        shared_before = 0
        if setup == "shared":
            shutil.copytree(seed / args.build_dir, shared, symlinks=True)
            shared_before = tree_bytes(shared)
            build_env = dict(build_env, **{args.shared_env: str(shared)})

        def worktree(index):
            tree = root / str(index)
            git(src, "worktree", "add", "-q", "--detach", str(tree), base)
            return tree

        def prepare(index):
            started = time.monotonic()
            tree = worktree(index)
            log = logs / f"{setup}-{index}-prep.log"
            agent_env = private_temp(build_env, scratch / "temp" / f"{setup}-{index}")
            prep_row = timed(args.test_cmd, tree, agent_env, log)
            if prep_row["rc"] != 0:
                raise RuntimeError(f"warm baseline failed tests: {log}")
            return {"wall_s": time.monotonic() - started,
                    "command_cpu_s": prep_row["command_cpu_s"]}

        def run_agent(index, patch):
            start = time.monotonic()
            snapshot_setup = setup in ("apfs", "overlay")
            if snapshot_setup:
                try:
                    output = command([str(args.swarm), "workspace", "create", str(root),
                                      str(index), str(snapshot), f"--{setup}"]).stdout
                except (OSError, RuntimeError):
                    if setup == "overlay" and (root / str(index)).exists():
                        (work / "cleanup-required").touch()
                    raise
                tree = Path(os.fsdecode(output).removesuffix("\n"))
                measure = tree.parent / "upper" if setup == "overlay" else tree
            else:
                tree = root / str(index) if warm else worktree(index)
                measure = tree
            create = time.monotonic() - start
            try:
                agent_env = private_temp(build_env, scratch / "temp" / f"{setup}-{index}")
                patch_env = agent_env
                if snapshot_setup:
                    patch_env = dict(agent_env, GIT_CEILING_DIRECTORIES=str(tree.parent))
                patch_start = time.monotonic()
                command(["git", "apply", "-"], cwd=tree, data=patch, env=patch_env)
                patch_s = time.monotonic() - patch_start
                log = logs / f"{setup}-{index}.log"
                timing = timed(args.test_cmd, tree, agent_env, log)
                sig, ntests = signature(log, timing["rc"], pattern)
                return {"agent": index, **timing, "sig": sig, "tests": ntests,
                        "create_s": create, "patch_s": patch_s,
                        "result_s": create + patch_s + timing["wall_s"],
                        "tree_mb": tree_bytes(measure) / 1e6}
            finally:
                if setup == "overlay":
                    try:
                        command([str(args.swarm), "workspace", "destroy", str(root), str(index)])
                    except (OSError, RuntimeError):
                        (work / "cleanup-required").touch()
                        raise

        warm = setup in ("warm", "warm-sccache")
        with cf.ThreadPoolExecutor(max_workers=jobs) as pool:
            prep_details = None
            if warm:
                started = time.monotonic()
                warm_rows = list(pool.map(prepare, range(count)))
                prep_details = {"wall_s": time.monotonic() - started, "agents": warm_rows}
                if cache:
                    prep_details["sccache"] = cache_stats(cache, build_env)
                    command([cache, "--zero-stats"], env=build_env)
            started = time.monotonic()
            free_before = shutil.disk_usage(root).free
            rows = list(pool.map(lambda task: run_agent(*task),
                                 enumerate(patch for _, patch in commits)))
            total = time.monotonic() - started
            free_delta = free_before - shutil.disk_usage(root).free
        result = {"wall_s": total, "agents": rows, "warmup": prep_details,
                  "volume_delta_mb": free_delta / 1e6,
                  "shared_build_growth_mb": (tree_bytes(shared) - shared_before) / 1e6
                  if setup == "shared" else 0.0}
        if cache:
            result.update(sccache=cache_stats(cache, build_env),
                          sccache_tree_mb=tree_bytes(cache_root) / 1e6)
        print(f"{setup}: {total:.2f}s after preparation", flush=True)
        return result

    results = {}
    for setup in args.setups:
        if setup == "warm-sccache":
            with compiler_cache(env, scratch) as (binary, cache_env):
                results[setup] = run_setup(setup, cache_env, binary)
        else:
            results[setup] = run_setup(setup, env)
    ref = {row["agent"]: row for row in results["cold"]["agents"]}
    print("\n| Setup | Prepare wall | Command CPU per task | Mean task wall | All tasks wall |"
          " Tree MB per agent | Wrong results |")
    print("| --- | --- | --- | --- | --- | --- | --- |")
    for setup, result in results.items():
        rows = result["agents"]
        wrong = [row["agent"] for row in rows if row["sig"] != ref[row["agent"]]["sig"]]
        result["wrong_agents"] = wrong
        tree_size = sum(row["tree_mb"] for row in rows) / count
        warmup = result["warmup"] or (prep if setup in ("apfs", "overlay", "shared") else None)
        prep_wall = f"{warmup['wall_s']:.2f}s" if warmup else "—"
        print(f"| {setup} | {prep_wall} | {mean(rows, 'command_cpu_s'):.2f}s | "
              f"{mean(rows, 'result_s'):.2f}s | {result['wall_s']:.2f}s | "
              f"{tree_size:.1f} | {len(wrong)} of {count} |")
    conflicts = sum(row["outcome"] == "conflict" for row in history)
    errors = sum(row["outcome"] == "apply_failed" for row in history)
    print(f"Historical integration: {conflicts} of {count} conflict, {errors} other apply failures")
    out = {"repo": str(args.repo), "base": base, "test_cmd": args.test_cmd,
           "jobs": jobs, "commits": [rev for rev, _ in commits], "skipped": skipped,
           "snapshot_prep": prep, "history_integration": history, "conflict_rate": conflicts / count,
           "setups": results}
    (work / "results.json").write_text(json.dumps(out, indent=2) + "\n")
    print(f"Details in {work}")


def mean(rows, key):
    return sum(row[key] for row in rows) / len(rows)


def cache_stats(binary, env):
    return json.loads(command([binary, "--show-stats", "--stats-format", "json"], env=env).stdout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--repo", required=True, type=Path)
    parser.add_argument("--base", required=True, help="revision every agent starts from")
    parser.add_argument("--agents", type=int, default=8)
    parser.add_argument("--jobs", type=int, default=0, help="concurrency (default: all)")
    parser.add_argument("--setups", default="cold,warm")
    parser.add_argument("--test-cmd", required=True)
    parser.add_argument("--paths", default="", help="comma-separated paths a commit must touch")
    parser.add_argument("--result-regex", default=r"(?m)^test \S+ \.\.\. (?:ok|FAILED|ignored)$")
    parser.add_argument("--shared-env", default="CARGO_TARGET_DIR")
    parser.add_argument("--build-dir", type=Path, default=Path("target"))
    parser.add_argument("--swarm", type=Path,
                        default=Path(__file__).resolve().parents[2] / "target/debug/swarm")
    parser.add_argument("--work", required=True, type=Path, help="new directory for results")
    args = parser.parse_args()
    args.paths = [path for path in args.paths.split(",") if path]
    args.setups = args.setups.split(",")
    if (set(args.setups) - set(SETUPS) or "cold" not in args.setups
            or len(set(args.setups)) != len(args.setups)):
        parser.error(f"setups must be unique and include cold; choose from {', '.join(SETUPS)}")
    if args.jobs < 0 or args.agents < 1:
        parser.error("--agents must be positive and --jobs nonnegative")
    if args.build_dir.is_absolute() or ".." in args.build_dir.parts or not args.build_dir.parts:
        parser.error("--build-dir must be a relative path inside the tree")
    if "overlay" in args.setups and (sys.platform != "linux" or os.geteuid() != 0):
        parser.error("overlay requires Linux and root")
    if "apfs" in args.setups and sys.platform != "darwin":
        parser.error("apfs requires macOS")
    if {"apfs", "overlay"}.intersection(args.setups):
        args.swarm = args.swarm.resolve()
        if not os.access(args.swarm, os.X_OK):
            parser.error("build swarm first with cargo build -p swarm-cli")
    work = args.work.resolve()
    repo = args.repo.resolve()
    if repo == work or repo in work.parents:
        parser.error("--work must be outside --repo")
    work.mkdir()
    scratch = work / "scratch"
    logs = work / "logs"
    scratch.mkdir()
    logs.mkdir()
    try:
        replay(args, work, scratch, logs)
    finally:
        if (work / "cleanup-required").exists():
            print(f"Workspace teardown failed. Scratch retained at {scratch}", file=sys.stderr)
        else:
            shutil.rmtree(scratch)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError) as error:
        sys.exit(str(error))
