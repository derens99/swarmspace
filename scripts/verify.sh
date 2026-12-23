#!/bin/sh
# Full verification includes plugin skill consistency and offline Python tests.
# Pass cargo test arguments (e.g. -p swarm-coord) for a focused Rust check.
# Exit 1 on a failed check, 2 if cargo's status cannot be read.

set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"

die() {
    printf 'verify: %s\n' "$*" >&2
    exit 2
}

if [ "$#" -eq 1 ] && { [ "$1" = "-h" ] || [ "$1" = "--help" ]; }; then
    cat <<'EOF'
Usage:
  sh scripts/verify.sh                 check plugin skills, offline Python tests,
                                       Rust formatting, Clippy and all Rust tests
  sh scripts/verify.sh ARG...          Rust checks with cargo test --locked ARG...
  sh scripts/verify.sh -h | --help     print this usage and exit 0

Explicit --all also runs full verification. Python and Rust totals are separate.
EOF
    exit 0
fi

cd "$ROOT"

# Runs one command after announcing it. A failure stops the script at once.
run_step() {
    printf 'verify: %s\n' "$*"
    "$@" || {
        printf 'verify: %s failed\n' "$*" >&2
        exit 1
    }
}

if [ "$#" -eq 0 ]; then
    set -- --all
fi

scratch="$(mktemp -d "${TMPDIR:-/tmp}/sw-verify.XXXXXXXX")"
trap 'rm -rf "$scratch"' EXIT
trap 'exit 1' HUP INT TERM
unset SWARM_BROKER_SOCK
export SWARM_HOME="$scratch/swarm"
export UV_CACHE_DIR="$scratch/uv-cache"

# Fresh fixture repositories only need info/exclude. Avoid copying the sample
# hooks thousands of times or picking up the developer's Git configuration.
mkdir -p "$scratch/template/info"
: > "$scratch/template/info/exclude"
export GIT_TEMPLATE_DIR="$scratch/template"
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1

if [ "$(uname -s)" = Darwin ]; then
    # Use the developer tools' Git directly when it meets the suite minimum.
    # Link only Git so the compiler, Python and other tools stay on PATH.
    if apple_git=$(xcrun --find git 2>/dev/null) &&
        "$apple_git" --version | awk -F '[ .]' '
            /^git version [0-9]+\.[0-9]+/ { ok = $3 > 2 || ($3 == 2 && $4 >= 40) }
            END { exit !ok }'; then
        mkdir "$scratch/bin"
        ln -s "$apple_git" "$scratch/bin/git"
        export PATH="$scratch/bin:$PATH"
        printf 'verify: using %s (%s)\n' "$apple_git" "$(git --version)"
    fi
    # Many integration tests wait on subprocesses. Allow modest overlap on
    # larger Macs while respecting an explicit libtest thread count.
    if [ -z "${RUST_TEST_THREADS:-}" ]; then
        case "$(sysctl -n hw.logicalcpu)" in
            10|11|12|13) export RUST_TEST_THREADS=14 ;;
        esac
    fi
fi

if [ "$#" -eq 1 ] && [ "$1" = --all ]; then
    run_step sh scripts/sync-plugin-skills.sh --check
    run_step uv run --no-project --offline python -B scripts/check-docs.py
    # Separate interpreters avoid collisions between modules such as report.py.
    # Discover autonomy/offline through its parent. Never discover fixture repos.
    for suite in bench/autonomy bench/breakthrough bench/head_to_head bench/model_matrix bench/protocols bench/campaign bench/reproduce; do
        run_step uv run --no-project --offline python -B - "$suite" "$scratch/counts" <<'PY'
import sys
import unittest

directory, counts = sys.argv[1:]
suite = unittest.defaultTestLoader.discover(directory, pattern="test_*.py")
result = unittest.TextTestRunner().run(suite)
if not result.testsRun:
    sys.exit(f"No offline tests found in {directory}")
if not result.wasSuccessful():
    sys.exit(1)
with open(counts, "a") as out:
    print(result.testsRun, len(result.skipped), len(result.expectedFailures), file=out)
PY
    done
    awk '{ ran += $1; skipped += $2; expected += $3 }
         END { printf "verify: Python: %d run, %d skipped, %d expected failures\n", ran, skipped, expected }' "$scratch/counts"
fi

run_step cargo fmt --all --check
run_step cargo clippy --all-targets --locked -- -D warnings

# The test output goes through tee to a file so that it can be counted. POSIX
# sh has no pipefail, so the left side of the pipe writes cargo's exit status
# to a second file and the status is read from there.
log="$scratch/cargo.log"
status_file="$scratch/status"
test_args="$*"

printf 'verify: cargo test --locked %s\n' "$test_args"
# `|| status=$?` keeps `set -e` from ending this subshell when the tests fail,
# which would leave the status file empty.
{
    status=0
    if [ "$(uname -s)" = Linux ] && command -v bwrap >/dev/null 2>&1; then
        set -- sh scripts/linux-fixtures.sh cargo test --locked "$@"
    else
        set -- cargo test --locked "$@"
    fi
    "$@" 2>&1 || status=$?
    echo "$status" > "$status_file"
} | tee "$log"

test_status="$(cat "$status_file")"
case "$test_status" in
'' | *[!0-9]*)
    die "could not read the exit status of cargo test from $status_file (got '$test_status')."
    ;;
esac

# Each "test result:" line looks like
#   test result: ok. 12 passed; 0 failed; 1 ignored; 0 measured; ...
# so the number before each keyword is the count for that keyword.
awk '
/^test result:/ {
    binaries++
    for (i = 1; i < NF; i++) {
        if ($(i + 1) == "passed;") passed += $i
        else if ($(i + 1) == "failed;") failed += $i
        else if ($(i + 1) == "ignored;") ignored += $i
    }
}
END { printf "%d %d %d %d\n", passed, failed, ignored, binaries }
' "$log" > "$scratch/totals"
read -r passed failed ignored binaries < "$scratch/totals"

if [ "$test_status" -ne 0 ]; then
    printf 'verify: cargo test --locked %s failed\n' "$test_args" >&2
fi
printf 'verify: %s passed, %s failed, %s ignored in %s test binaries\n' \
    "$passed" "$failed" "$ignored" "$binaries"

[ "$test_status" -eq 0 ]
