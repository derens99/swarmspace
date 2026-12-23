#!/bin/sh
# Only for the trusted integration fixtures, which coordinate scripted workers
# with marker files under temp_dir(). Never add this to a user's shell profile.
set -eu
test "$(uname -s)" = Linux
real=$(command -v bwrap) || { echo "linux-fixtures: install bubblewrap" >&2; exit 1; }
"$real" --ro-bind / / --dev /dev --proc /proc --unshare-pid --unshare-net -- true ||
    { echo "linux-fixtures: bubblewrap needs working user, PID and network namespaces and /proc" >&2; exit 1; }
scratch=$(mktemp -d /tmp/swtest.XXXXXXXX)
trap 'rm -rf "$scratch"' EXIT
trap 'exit 1' HUP INT TERM
mkdir "$scratch/bin" "$scratch/t" "$scratch/home"
export SWARM_HOME="$scratch/home" TMPDIR="$scratch/t"
export SWARM_FIXTURES="$TMPDIR"
ln -s "$real" "$scratch/bin/runtime"
# Add just the suite scratch mount after the private /tmp. The actual sandbox
# still overlays the read-only source, coordinator and private worker mounts.
cat > "$scratch/bin/bwrap" <<'SH'
#!/bin/sh
set -eu
bin=${0%/*}
if [ "$#" -ge 9 ] && [ "$1 $2 $3 $4 $5 $6 $7 $8 $9" = '--ro-bind / / --dev /dev --proc /proc --tmpfs /tmp' ]; then
    shift 9
    set -- --ro-bind / / --dev /dev --proc /proc --tmpfs /tmp \
        --bind "${bin%/*}/t" "${bin%/*}/t" "$@"
fi
exec "$bin/runtime" "$@"
SH
chmod 700 "$scratch/bin/bwrap"
# In a container, a non-root user can mount an overlay in a private mount
# namespace. Scope the UID mapping to the lazy workspace benchmark.
if command -v unshare >/dev/null 2>&1; then
    cat > "$scratch/bin/workspace-test" <<'SH'
#!/bin/sh
case "${1##*/}" in
    lazy_scale-*)
        # A container's overlay cannot itself host another overlay upper.
        # Give only this benchmark a fresh tmpfs in its private namespace.
        exec unshare --map-root-user --mount sh -ec '
            mount -t tmpfs -o size=256m tmpfs "$TMPDIR"
            exec "$@"
        ' sh "$@" ;;
    *) exec "$@" ;;
esac
SH
    chmod 700 "$scratch/bin/workspace-test"
    case "$(rustc -vV)" in
        *"host: aarch64-unknown-linux-gnu"*) export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUNNER="$scratch/bin/workspace-test" ;;
        *"host: x86_64-unknown-linux-gnu"*) export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER="$scratch/bin/workspace-test" ;;
    esac
fi
PATH="$scratch/bin:$PATH" "$@"
