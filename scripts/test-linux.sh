#!/bin/sh
# Runs the project's checks (fmt, clippy, tests) in a Linux container, so a
# macOS developer can verify the Linux build locally.
#
# Last run end to end on 2026-12-13 (Colima, aarch64).
#
# Usage: sh scripts/test-linux.sh
#
# Environment:
#   CONTAINER_CLI  container CLI to use (default: docker)
#   PLATFORM       optional: linux/amd64 or linux/arm64, the architecture the
#                  container runs as. Unset or empty uses the runtime's native
#                  one (aarch64 on an Apple Silicon Mac). An emulated run is
#                  several times slower, and the wall-clock bounds of some
#                  integration tests may not hold under emulation: rerun a
#                  failing timing test alone before investigating.
#
# What it does:
#   - starts a debian:trixie container (Debian 13 ships Git 2.47; Debian 12
#     has 2.39, below the 2.40 some options need), with --init as PID 1 so
#     the signal tests can see killed agents being reaped;
#   - copies the Rust toolchain out of the rust:1.87.0 image with docker cp,
#     so the Linux toolchain matches rust-toolchain.toml;
#   - installs git, gcc, libc6-dev, procps, python3, bubblewrap, sqlite3 and ca-certificates with
#     apt, and adds clippy and rustfmt with rustup (a download);
#   - copies HEAD in with git archive (committed content only; uncommitted
#     changes are not tested);
#   - runs cargo fmt, clippy and test as a non-root user;
#   - removes the containers on exit.

set -eu

CLI="${CONTAINER_CLI:-docker}"
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
RUST_VERSION="1.87.0"
BASE_IMAGE="debian:trixie"
RUST_IMAGE="rust:$RUST_VERSION"
NAME="swarm-linux-check-$$"
RUST_NAME="$NAME-rust"
USER_NAME="dev"
HOME_DIR="/home/$USER_NAME"
SRC="$HOME_DIR/swarm"

die() {
    printf 'test-linux: %s\n' "$*" >&2
    exit 1
}

step() {
    printf '\n==> %s\n' "$*"
}

cleanup() {
    "$CLI" rm -f "$NAME" "$RUST_NAME" >/dev/null 2>&1 || true
}
trap cleanup EXIT
trap 'exit 130' INT TERM HUP

# Validated first, before the CLI, the daemon or the Git state is looked at.
PLATFORM_FLAGS=""
if [ -n "${PLATFORM:-}" ]; then
    case "$PLATFORM" in
        linux/amd64|linux/arm64)
            PLATFORM_FLAGS="--platform $PLATFORM"
            ;;
        *)
            printf 'test-linux: PLATFORM=%s is not supported. Use linux/amd64 or linux/arm64, or leave PLATFORM unset for the native architecture.\n' "$PLATFORM" >&2
            exit 2
            ;;
    esac
fi

command -v "$CLI" >/dev/null 2>&1 ||
    die "container CLI '$CLI' is not installed or not on PATH. Install Docker, or set CONTAINER_CLI to a compatible CLI."
"$CLI" info >/dev/null 2>&1 ||
    die "'$CLI info' failed, so the $CLI daemon is not running. Start it (for Colima: colima start) and run this again."
command -v git >/dev/null 2>&1 ||
    die "git is not installed on this machine; it is needed to archive HEAD."

if [ -n "$(git -C "$ROOT" status --porcelain --untracked-files=no)" ]; then
    printf 'test-linux: warning: uncommitted changes are not copied; only HEAD is tested\n' >&2
fi

step "Pulling $BASE_IMAGE and $RUST_IMAGE (platform: ${PLATFORM:-native})"
# PLATFORM_FLAGS is empty or one validated "--platform <value>" pair, so the
# unquoted expansion below is safe.
"$CLI" pull $PLATFORM_FLAGS "$BASE_IMAGE" >/dev/null || die "could not pull $BASE_IMAGE"
"$CLI" pull $PLATFORM_FLAGS "$RUST_IMAGE" >/dev/null || die "could not pull $RUST_IMAGE"

step "Starting the $BASE_IMAGE container"
"$CLI" run -d --init $PLATFORM_FLAGS --name "$NAME" \
    -e RUSTUP_HOME=/usr/local/rustup \
    -e CARGO_HOME="$HOME_DIR/.cargo" \
    -e PATH=/usr/local/cargo/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin \
    "$BASE_IMAGE" sleep infinity >/dev/null ||
    die "could not start a $BASE_IMAGE container named $NAME"
step "Container architecture (uname -m)"
"$CLI" exec "$NAME" uname -m || die "could not run uname -m in $NAME"

step "Copying the Rust $RUST_VERSION toolchain from $RUST_IMAGE"
"$CLI" create $PLATFORM_FLAGS --name "$RUST_NAME" "$RUST_IMAGE" >/dev/null ||
    die "could not create a container from $RUST_IMAGE"
for dir in rustup cargo; do
    "$CLI" cp "$RUST_NAME:/usr/local/$dir" - | "$CLI" cp - "$NAME:/usr/local/" ||
        die "could not copy /usr/local/$dir from $RUST_IMAGE"
done
"$CLI" rm -f "$RUST_NAME" >/dev/null

step "Installing git, gcc, libc6-dev, procps, python3, bubblewrap, sqlite3 and ca-certificates"
"$CLI" exec "$NAME" sh -c '
    set -e
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y -qq --no-install-recommends \
        git gcc libc6-dev procps python3 bubblewrap sqlite3 ca-certificates >/dev/null
' || die "apt could not install the packages (see the apt errors above)"

step "Creating the non-root user '$USER_NAME' and copying HEAD"
"$CLI" exec "$NAME" sh -c "
    set -e
    useradd --create-home --shell /bin/sh $USER_NAME
    chown -R $USER_NAME:$USER_NAME /usr/local/rustup /usr/local/cargo
    mkdir -p $SRC
" || die "could not create user $USER_NAME"
git -C "$ROOT" archive --format=tar HEAD | "$CLI" cp - "$NAME:$SRC/" ||
    die "could not copy HEAD into the container"
"$CLI" exec "$NAME" chown -R "$USER_NAME:$USER_NAME" "$SRC" ||
    die "could not give $USER_NAME the source tree"
"$CLI" exec -u "$USER_NAME" "$NAME" git config --global user.name "swarm linux check" &&
    "$CLI" exec -u "$USER_NAME" "$NAME" git config --global user.email "swarm-linux-check@example.invalid" ||
    die "could not set git user.name and user.email"

# The rust image installs the minimal profile: no Clippy or rustfmt.
step "Adding clippy and rustfmt"
"$CLI" exec -u "$USER_NAME" -w "$SRC" "$NAME" rustup component add clippy rustfmt ||
    die "rustup could not add clippy and rustfmt (this step downloads them)"

step "Checking the toolchain"
"$CLI" exec -u "$USER_NAME" -w "$SRC" "$NAME" sh -c 'rustc --version && cargo --version && cargo fmt --version && cargo clippy --version && git --version' ||
    die "the Rust toolchain in $RUST_IMAGE is missing rustc, cargo, rustfmt or clippy"

run_check() {
    label="$1"
    shift
    step "$label"
    "$CLI" exec -u "$USER_NAME" -w "$SRC" "$NAME" "$@" ||
        die "FAILED: $label"
}

run_check "cargo fmt --all --check" cargo fmt --all --check
run_check "cargo clippy --all-targets --locked -- -D warnings" \
    cargo clippy --all-targets --locked -- -D warnings
run_check "cargo test --locked --all" sh scripts/linux-fixtures.sh cargo test --locked --all
run_check "sandbox regression without fixture mounts" sh -ec '
    SWARM_HOME=$(mktemp -d)
    export SWARM_HOME
    cargo test --locked -p swarm-cli --test cli_workflows sandbox_and_sidecars::
'

printf '\ntest-linux: all checks passed on Linux (%s, Rust %s)\n' "$BASE_IMAGE" "$RUST_VERSION"
