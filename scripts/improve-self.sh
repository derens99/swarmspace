#!/bin/sh
# Freeze the current coordinator and independent probes for one local run.
set -eu

usage() {
    echo "usage: sh scripts/improve-self.sh [--execute]"
    echo "Default: audit committed HEAD. --execute: allow bounded Codex repairs on a review branch."
}

if [ "$#" -gt 1 ]; then usage >&2; exit 2; fi
case "${1-}" in
    "") ;;
    -h|--help) usage; exit 0 ;;
    --execute)
        runner=${CODEX_BIN:-${CODEX_APP_RUNTIME_CLI_PATH:-$(command -v codex || true)}}
        case "$runner" in
            /*) if [ ! -f "$runner" ] || [ ! -x "$runner" ]; then
                    echo "improve-self: CODEX_BIN is not executable: $runner" >&2
                    exit 2
                fi ;;
            *) echo "improve-self: set CODEX_BIN to an absolute Codex executable path" >&2; exit 2 ;;
        esac ;;
    *) echo "improve-self: unexpected option '$1'" >&2; usage >&2; exit 2 ;;
esac

cd "$(dirname "$0")/.."
umask 077
# Keep the exported probe outside the checkout and out of private Linux /tmp.
home=${SWARM_HOME:-"$HOME/.swarm"}
mkdir -p "$home"
home=$(cd "$home" && pwd -P)
case "$home/" in
    "$(pwd -P)/"*) echo "improve-self: SWARM_HOME must be outside the repository: $home" >&2; exit 2 ;;
esac
work=$(mktemp -d "$home/self-check.XXXXXXXX")
echo "improve-self: coordinator and policy in $work" >&2
export SWARM_HOME="$work/state"
# The build cache belongs to the coordinator. Never share it with candidates.
cargo build --offline --locked -q -p swarm-cli --bin swarm --example v1_readiness
bin=${CARGO_TARGET_DIR:-target}/debug
cp "$bin/swarm" "$work/swarm"
"$bin/examples/v1_readiness" "$work/checks" >&2
unset CARGO_TARGET_DIR
policy="$work/checks/policy.json"
if [ "${1-}" = --execute ]; then
    exec "$work/swarm" improve . --policy "$policy" --json --execute \
        --jobs 2 --max-rounds 4 --max-cost-usd 2 \
        --test 'cargo fmt --all --check && cargo clippy --all-targets --locked -- -D warnings && cargo test --locked -p swarm-cli --bin swarm' \
        --goal "Fix failing reliability checks in the assigned files. Preserve tests and working behavior." \
        -- "$runner" -a never exec --ephemeral --json --sandbox workspace-write -
fi
exec "$work/swarm" improve . --policy "$policy" --json
