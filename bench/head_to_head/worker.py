"""The same isolated, single-turn Codex worker in all three treatments (macOS)."""

import json
import os
from pathlib import Path

MODEL = "gpt-6-luna"
EFFORT = "medium"


def main():
    tree = Path.cwd().resolve()
    permissions = {
        ":minimal": "read",
        "/opt/homebrew": "read",
        "/Library/Developer/CommandLineTools": "read",
        "/private/tmp": "deny",
        str(tree): "read",
        str(tree / "storefront"): "write",
        str(tree / "tests"): "write",
        str(tree / "SPEC.md"): "write",
        str(tree / ".git"): "deny",
    }
    table = ",".join(f"{json.dumps(k)}={json.dumps(v)}" for k, v in permissions.items())
    cli = os.environ["MATCH_CODEX"]
    env = {k: v for k, v in os.environ.items()
           if k not in {"OPENAI_API_KEY", "OPENAI_BASE_URL", "OPENAI_API_BASE", "CODEX_API_KEY"}}
    os.execve(cli, [
        cli, "-a", "never", "exec", "--ignore-user-config", "--ignore-rules", "--ephemeral",
        "--json", "--disable", "multi_agent", "--disable", "multi_agent_v2", "-m", MODEL,
        "-c", f'model_reasoning_effort="{EFFORT}"', "-c", 'model_provider="openai"',
        "-c", 'web_search="disabled"', "-c", 'shell_environment_policy.inherit="core"',
        "-c", "allow_login_shell=false", "-c", 'default_permissions="matched"',
        "-c", "permissions.matched.filesystem={" + table + "}", "-",
    ], env)


if __name__ == "__main__":
    main()
