"""ChatGPT-authenticated Codex runner for the scale experiments (macOS).

SCALE_CODEX_MODEL and SCALE_CODEX_EFFORT choose the model and reasoning effort
(default gpt-6.2-sol at high, the pair the scale preflight result was run on).
"""

import json
import os
import re
import subprocess
import sys
from pathlib import Path

CLI = Path("/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex")
MODEL = os.environ.get("SCALE_CODEX_MODEL", "gpt-6.2-sol")
EFFORT = os.environ.get("SCALE_CODEX_EFFORT", "high")
PROFILE = "swarm-scale"


def check_settings():
    """Both values are spliced into Codex `-c` arguments, so keep them to plain names."""
    for name, value in (("SCALE_CODEX_MODEL", MODEL), ("SCALE_CODEX_EFFORT", EFFORT)):
        if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]*", value):
            raise SystemExit(f"{name} must be a plain model or effort name, not {value!r}.")


def runner_env():
    excluded = {"OPENAI_API_KEY", "CODEX_API_KEY", "OPENAI_BASE_URL", "OPENAI_API_BASE"}
    return {key: value for key, value in os.environ.items() if key not in excluded}


def codex_info(cli):
    env = runner_env()
    status = subprocess.check_output([cli, "login", "status"], env=env, text=True,
                                     stderr=subprocess.STDOUT).strip()
    if status != "Logged in using ChatGPT":
        raise SystemExit("Scale runner requires an existing ChatGPT login.")
    version = subprocess.check_output([cli, "--version"], env=env, text=True).strip()
    return {"cli": str(cli), "version": version, "auth": "ChatGPT", "model": MODEL, "effort": EFFORT}


def filesystem_config(tree):
    tree = tree.resolve()
    worker, run, trial = tree.parents[:3]
    if tree.name != "tree" or not worker.name.startswith("agent-") or not run.name.startswith("run-"):
        raise SystemExit("Unexpected scale worker checkout layout.")
    base = trial / run.name.replace("run-", "repo-", 1)
    paths = {
        ":minimal": "read",
        "/opt/homebrew": "read",
        "/Library/Developer/CommandLineTools": "read",
        "/private/tmp": "deny",
        str(trial): "deny",
        str(worker): "write",
        str(tree / ".git"): "write",
        str(trial / "check_feedback.py"): "read",
        str(run / "tip"): "read",
        str(run / "objects.git" / "objects"): "read",
        str(base / ".git" / "objects"): "read",
    }
    table = ",".join(f"{json.dumps(path)}={json.dumps(access)}" for path, access in paths.items())
    return f"permissions.{PROFILE}.filesystem={{{table}}}"


def main():
    check_settings()
    cli = Path(os.environ.get("SCALE_CODEX_BIN", CLI)).resolve()
    info = codex_info(cli)
    if sys.argv[1:] == ["--describe"]:
        print(json.dumps(info))
        return
    env = runner_env()
    tree = Path.cwd()
    git_env = 'shell_environment_policy.set={GIT_CONFIG_GLOBAL="/dev/null",GIT_CONFIG_NOSYSTEM="1"}'
    args = [str(cli), "-a", "never", "exec", "--ignore-user-config", "--ignore-rules", "--ephemeral",
            "--json", "--disable", "multi_agent", "--disable", "multi_agent_v2", "-m", MODEL,
            "-c", f'model_reasoning_effort="{EFFORT}"', "-c", 'model_provider="openai"',
            "-c", 'web_search="disabled"', "-c", 'shell_environment_policy.inherit="core"',
            "-c", "allow_login_shell=false", "-c", git_env,
            "-c", f'default_permissions="{PROFILE}"', "-c", filesystem_config(tree), "-"]
    os.execve(cli, args, env)


if __name__ == "__main__":
    main()
