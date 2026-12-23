#!/bin/sh
# Prepare disposable Ubuntu GitHub runners for the real sandbox tests.
set -eu
[ "${RUNNER_ENVIRONMENT:-}" = github-hosted ] || {
    echo 'ci-linux: requires a GitHub-hosted runner' >&2
    exit 1
}
sudo apt-get update
sudo apt-get install -y bubblewrap sqlite3 apparmor
# Ubuntu restricts unprivileged user namespaces. Scope the exception to
# runner-only copies of these two tools, leaving the host policy intact.
if [ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns 2>/dev/null || true)" = 1 ]; then
    for tool in bwrap unshare; do
        sudo install -m 0755 "/usr/bin/$tool" "/usr/local/bin/$tool"
        sudo apparmor_parser -r <<PROFILE
abi <abi/4.0>,
include <tunables/global>
profile swarm-ci-$tool /usr/local/bin/$tool flags=(unconfined) {
    userns,
}
PROFILE
    done
fi
bwrap --ro-bind / / --unshare-pid -- true
unshare --map-root-user --mount true
