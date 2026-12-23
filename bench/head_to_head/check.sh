#!/bin/sh
# Only trusted controller commands reach this wrapper. Run the fixture in a
# read-only sandbox with no network and no inherited model credentials.
set -eu
exec env -i PATH="$PATH" HOME="$HOME" TMPDIR="${TMPDIR:-/tmp}" \
  uv run --no-project --offline --no-cache --python "$MATCH_PYTHON" -- \
  /usr/bin/sandbox-exec -p '(version 1)
(allow default)
(deny network*)
(deny file-write*)
(allow file-write* (literal "/dev/null"))
(deny file-read* (subpath (param "PRIVATE")))' -D "PRIVATE=$HOME/.codex" "$@"
