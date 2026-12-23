#!/bin/sh
# Copy the canonical plugin skill to the other plugins.
# Usage: sh scripts/sync-plugin-skills.sh [--check]
# With --check, change nothing and exit 1 if any copy differs.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
src="$root/plugins/claude-code/skills/swarmspace/SKILL.md"
mode=sync
case "${1:-}" in
  "") ;;
  --check) mode=check ;;
  *) echo "usage: sh scripts/sync-plugin-skills.sh [--check]" >&2; exit 2 ;;
esac

if [ ! -f "$src" ]; then
  echo "missing canonical skill: $src" >&2
  exit 2
fi

status=0
for plugin in antigravity codex; do
  dest="$root/plugins/$plugin/skills/swarmspace/SKILL.md"
  if [ "$mode" = check ]; then
    if ! cmp -s "$src" "$dest"; then
      echo "differs from plugins/claude-code: plugins/$plugin/skills/swarmspace/SKILL.md" >&2
      status=1
    fi
  else
    mkdir -p "$(dirname "$dest")"
    cp "$src" "$dest"
    echo "synced plugins/$plugin/skills/swarmspace/SKILL.md"
  fi
done
exit "$status"
