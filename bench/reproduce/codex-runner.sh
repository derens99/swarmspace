#!/bin/sh
# JSON-on-stdout adapter. Auth still uses the existing Codex home.
# Optional overrides: CODEX_BIN, CODEX_MODEL, CODEX_EFFORT.
set -eu
codex_bin="${CODEX_BIN:-codex}"
effort="${CODEX_EFFORT:-medium}"
result=$(mktemp)
trap 'rm -f "$result"' EXIT
if [ -n "${CODEX_MODEL:-}" ]; then
  "$codex_bin" exec --ignore-user-config --ephemeral --skip-git-repo-check \
    -s read-only -m "$CODEX_MODEL" -c 'approval_policy="never"' \
    -c 'features.shell_tool=false' \
    -c "model_reasoning_effort=\"$effort\"" --output-last-message "$result" - >/dev/null
else
  "$codex_bin" exec --ignore-user-config --ephemeral --skip-git-repo-check \
    -s read-only -c 'approval_policy="never"' \
    -c 'features.shell_tool=false' \
    -c "model_reasoning_effort=\"$effort\"" --output-last-message "$result" - >/dev/null
fi
cat "$result"
