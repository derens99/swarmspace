#!/bin/sh
# Swarm worker runner. The pilot controller sets PILOT_UV_PROJECT and the
# TOML filesystem entries that keep reference changes and scorers out of reach.
set -eu

codex_bin=${CODEX_BIN:-/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex}
: "${PILOT_UV_PROJECT:?Set PILOT_UV_PROJECT to the locked test environment}"
: "${PILOT_DENY_PATHS_TOML:?Set PILOT_DENY_PATHS_TOML to the pilot filesystem deny table}"

unset OPENAI_API_KEY CODEX_API_KEY OPENAI_BASE_URL OPENAI_API_BASE
if [ "$("$codex_bin" login status 2>&1)" != 'Logged in using ChatGPT' ]; then
    printf '%s\n' 'Pilot requires an existing ChatGPT login.' >&2
    exit 1
fi

{
    cat
    printf '\n%s\n' 'Work only on the assigned task in this scratch checkout. Leave changes in the working tree for Swarm. Do not commit or search for upstream solutions, other workers, or held-out evaluation files.'
    printf '%s\n' "From this checkout, run PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 uv --no-cache run --project '$PILOT_UV_PROJECT' --offline --no-sync python -B -m pytest -q -p no:cacheprovider --deselect=tests/test_socketutils.py::test_socketutils_netstring --deselect=tests/test_socketutils.py::test_socketutils_netstring_timeout --deselect=tests/test_tbutils_parsed_exc.py::test_parsed_exc_with_anchor tests. The queue also runs the two localhost socket tests, which require network access outside this worker sandbox."
} | "$codex_bin" -a never exec --ignore-user-config --ignore-rules --ephemeral --json \
    --disable multi_agent --disable multi_agent_v2 \
    -m gpt-6.2-sol -c 'model_reasoning_effort="high"' -c 'model_provider="openai"' \
    -c 'web_search="disabled"' -c 'shell_environment_policy.inherit="core"' \
    -c 'default_permissions="swarm-pilot"' -c 'permissions.swarm-pilot.extends=":workspace"' \
    -c "permissions.swarm-pilot.filesystem=$PILOT_DENY_PATHS_TOML" -
