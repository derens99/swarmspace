#!/bin/sh
set -eu
cat >/dev/null
: "${SWARM_PILOT_PATCHES:?Set the directory of archived worker patches}"
: "${SWARM_WORKER_INDEX:?Run under swarm run}"
patch_file="$SWARM_PILOT_PATCHES/agent-$SWARM_WORKER_INDEX.patch"
git apply --whitespace=nowarn "$patch_file"
