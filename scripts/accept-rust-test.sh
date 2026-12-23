#!/bin/sh
# A zero-test Cargo run exits successfully. Require the named test to pass.
set -eu

usage() {
    echo 'usage: sh scripts/accept-rust-test.sh <package> <lib|integration-target> <fully-qualified-test> [more-tests...]' >&2
    exit 2
}

[ "$#" -ge 3 ] && [ -n "$1" ] && [ -n "$2" ] || usage
package=$1
target=$2
shift 2

# Older task files identify the original test file by its Cargo target.
prefix=
case "$package" in
    swarm-cli|swarm-queue)
        for group in cli_commands cli_workflows cli_automation queue_integration queue_runs; do
            root="crates/$package/tests/$group.rs"
            if [ -f "$root" ] && grep -Fxq "mod $target;" "$root"; then
                prefix="$target::"
                target=$group
                break
            fi
        done ;;
esac

tmp=$(mktemp "${TMPDIR:-/tmp}/accept-rust-test.XXXXXXXX")
trap 'rm -f "$tmp"' EXIT
trap 'exit 1' HUP INT TERM

for name do
    case "$name" in
        ''|-*|*'
'*) usage ;;
    esac
    name="$prefix$name"
    status=0
    if [ "$target" = lib ]; then
        cargo test --locked -p "$package" --lib "$name" -- --exact >"$tmp" 2>&1 || status=$?
    else
        cargo test --locked -p "$package" --test "$target" "$name" -- --exact >"$tmp" 2>&1 || status=$?
    fi
    if [ "$status" -ne 0 ] || ! grep -Fxq "test $name ... ok" "$tmp"; then
        printf 'accept-rust-test: %s did not pass (cargo exit %s)\n' "$name" "$status" >&2
        cat "$tmp" >&2
        exit 1
    fi
done
