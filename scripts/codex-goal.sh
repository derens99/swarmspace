#!/bin/sh
# Codex adapter for a scoped swarm goal. Run the copy in the trusted
# coordinator checkout, not a relative script from the working tree.
set -eu
umask 077
cli=${CODEX_APP_RUNTIME_CLI_PATH:-codex}
mode=read-only
preamble='No network, delegation, builds, tests, git operations or external resources.'
if [ -n "${SWARM_WORK_PATHS:-}" ]; then
    mode=workspace-write
    if [ "${SWARM_ALLOW_TESTS:-0}" = 1 ]; then
        preamble='No network, delegation, git operations or external resources. Local tests and checks in this checkout are permitted.'
        instruction="Edit only the following files in this checkout and verify with local tests before exiting. $SWARM_WORK_PATHS"
    else
        instruction="Edit only the following files in this checkout. The controller runs the checks. $SWARM_WORK_PATHS"
    fi
else
    instruction='Read only. Follow the requested planning output format exactly.'
fi
reply=$(mktemp "${TMPDIR:-/tmp}/swarm-codex.XXXXXXXX")
trap 'rm -f "$reply"' EXIT
{
    printf '%s\n%s\n' "$preamble" "$instruction"
    cat
} | "$cli" -a never exec --ignore-user-config --ignore-rules --ephemeral \
    --disable multi_agent --disable multi_agent_v2 -c 'web_search="disabled"' \
    -c 'shell_environment_policy.inherit="core"' -c 'allow_login_shell=false' \
    --sandbox "$mode" --json --output-last-message "$reply" - >/dev/null
test -s "$reply" || { echo "codex-goal: missing Codex response in $reply" >&2; exit 1; }
cat "$reply"
