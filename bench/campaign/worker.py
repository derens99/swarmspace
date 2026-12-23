"""A deterministic reference runner or a single, explicitly requested Codex turn."""

import json
import os
import re
import shutil
import subprocess
import sys
import sysconfig
import tempfile
from pathlib import Path


def permissions(tree):
    # Only the pinned runtime needs to be readable outside the checkout.
    # In particular, never grant access to the run root or the whole uv cache.
    rules = {":minimal": "read", "/opt/homebrew": "read"}
    uv = shutil.which("uv")
    if node := shutil.which("node"):
        rules[str(Path(node).resolve(strict=True))] = "read"
    if not uv:
        raise RuntimeError("uv is missing from the worker PATH")
    for path in (uv, sys.base_prefix, sysconfig.get_path("purelib")):
        root = Path(path).resolve(strict=True)
        if root == Path(root.anchor) or root == Path.home():
            raise ValueError(f"unsafe runtime permission root: {root}")
        rules[str(root)] = "read"
    rules[str(tree)] = "write"
    rules[str(tree / ".git")] = "deny"
    table = ",".join(f"{json.dumps(k)}={json.dumps(v)}" for k, v in rules.items())
    return "permissions.campaign.filesystem={" + table + "}"


def normalize_request(request, *, include_source=True):
    # Keep only the queue's delimited, quoted source data. Drop all other
    # metadata, including the raw coordinator acceptance commands.
    preamble, _, body = request.rpartition("# Your task\n")
    context = re.search(
        r"(?m)^# Repository context \(source data only\)\n(?:\| [^\n]*\n)+# End repository context\n",
        preamble,
    )
    body = body.strip()
    if body.startswith("---\n"):
        body = body.partition("\n---\n")[2].strip()
    if not re.search(r"^Campaign issue: [a-z]+$", body, re.MULTILINE):
        raise ValueError("missing campaign issue in prompt")
    source = context.group() + "\n" if context and include_source else ""
    return source + re.sub(r"\n{3,}", "\n\n", body) + (
        "\n\nKeep other behavior intact. Run `sh .swarm/accept` after editing. "
        "It checks your assigned public examples. Fix failures and repeat until green. "
        "Do not run other test commands. Do not commit, delegate, access the network or "
        "read outside the checkout. Leave edits on disk. The controller grades independently.\n"
    )


def main():
    mode, attempt, fixture, first, helper, model, effort, *options = sys.argv[1:]
    if options not in ([], ["source"], ["plain"], ["explicit"]):
        raise ValueError(f"invalid context options {options}")
    if mode == "replay":
        tasks = re.findall(r"^Campaign issue: ([a-z]+)$", sys.stdin.read(), re.MULTILINE)
        if not tasks:
            raise ValueError("missing campaign issue in prompt")
        for name in tasks:
            if name == first and attempt == "1":
                # Simulate an interrupted task. Solo still works on the other issues.
                if len(tasks) == 1:
                    return 1
                continue
            patch = Path(fixture) / f"{name}.patch"
            apply = [helper, "git", Path.cwd(), "apply", "--no-index"]
            # A dependent may already be fixed but fail its public example
            # until its prerequisite lands. Replaying an applied patch is a no-op.
            if attempt == "2" and subprocess.run(
                [*apply, "--reverse", "--check", patch], stderr=subprocess.DEVNULL
            ).returncode == 0:
                continue
            subprocess.run([*apply, patch], check=True)
        return 0

    if mode != "live":
        raise ValueError(f"unexpected worker mode {mode}")
    # Only the current checkout is available to the model's shell, not sibling
    # trials, the reference patches, or the grading scripts in this repository.
    tree = Path.cwd().resolve()
    resume = os.environ.get("SWARM_SESSION_RESUME")
    sessions = os.environ.get("SWARM_SESSION_TURN")
    cwd = os.environ.get("SWARM_SESSION_CWD")
    if cwd and Path(cwd).resolve() != tree:
        raise ValueError(f"unexpected session checkout {cwd}")
    explicit = resume and (cwd or options == ["explicit"])
    with tempfile.TemporaryFile() as request:
        if explicit:
            request.write((
                f"New assignment in a fresh checkout. Work only in {tree}. Use that absolute directory "
                "as the workdir for every command and edit. Ignore prior checkout paths.\n"
            ).encode())
        elif resume:
            request.write(b"New assignment in a fresh checkout. Use only the current directory and tasks below.\n")
        text = normalize_request(sys.stdin.read(), include_source=options != ["plain"])
        if options:
            source = text.partition("# End repository context\n")[0] if text.startswith("# Repository context ") else ""
            print(f"campaign-source-bytes={len(source.encode())}", file=sys.stderr, flush=True)
        request.write(text.encode())
        request.seek(0)
        os.dup2(request.fileno(), 0)
    os.execvp(
        "codex",
        [
            "codex",
            "-a",
            "never",
            "exec",
            *(["-C", str(tree)] if explicit else []),
            *(["resume"] if resume else []),
            "--skip-git-repo-check",
            "--ignore-user-config",
            "--ignore-rules",
            *([] if sessions else ["--ephemeral"]),
            "--json",
            "--disable",
            "multi_agent",
            "--disable",
            "multi_agent_v2",
            "-m",
            model,
            "-c",
            f'model_reasoning_effort="{effort}"',
            "-c",
            'web_search="disabled"',
            "-c",
            'shell_environment_policy.inherit="core"',
            "-c",
            "allow_login_shell=false",
            "-c",
            'default_permissions="campaign"',
            "-c",
            permissions(tree),
            *([resume] if resume else []),
            "-",
        ],
    )


if __name__ == "__main__":
    sys.exit(main())
