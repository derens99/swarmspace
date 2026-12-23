#!/bin/sh
# Runner that replays stored submissions as the workers and uses a live agent
# only for repairs, so integration rules can be compared on identical work.
# SWARM_REPLAY names the run directory of an earlier `swarm run` without
# --union or --repair. Workers finish in that run's order.
prompt=$(cat)
case "$prompt" in
"You are the integrator"*)
    printf '%s' "$prompt" | "$(dirname "$0")/haiku.sh"
    exit ;;
esac
agent=$(basename "$(dirname "$PWD")")
source="$SWARM_REPLAY/$agent/tree"
rank=$(grep -n "^$agent	" "$SWARM_REPLAY/results.tsv" | head -n 1 | cut -d: -f1)
sleep "$rank"
git -C "$source" archive refs/swarm/submission | tar -x -f - -C . || exit 1
git ls-files | while IFS= read -r path; do
    git -C "$source" cat-file -e "refs/swarm/submission:$path" 2>/dev/null || rm -f "$path"
done
