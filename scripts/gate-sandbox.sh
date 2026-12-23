#!/bin/sh
# Run one gate command inside an OS sandbox.
#
# Use it as the gate wrapper, with an absolute path:
#   swarm run --gate-wrapper 'sh /abs/path/to/scripts/gate-sandbox.sh' ...
# Swarmspace then runs `sh gate-sandbox.sh sh -c '<command>'` with the checkout
# as the working directory. The exit status is the command's.
#
# Both platforms allow writes to the checkout, private temporary storage,
# build outputs and explicit SWARM_GATE_SANDBOX_WRITE directories. IP
# networking remains available. macOS also restricts IPC and credential reads.
# Environment:
#   SWARM_GATE_SANDBOX=1           already sandboxed (nesting is not possible on
#                                  macOS): run the command directly.
#   SWARM_GATE_SANDBOX_WRITE=a:b   extra writable directories, colon-separated.
#   SWARM_GATE_SANDBOX_OPTIONAL=1  if the sandbox tool is missing, warn and run
#                                  the command unsandboxed instead of exit 126.
set -euf

if [ "$#" -eq 0 ]; then
  echo "usage: sh scripts/gate-sandbox.sh <command> [args...]" >&2
  exit 2
fi

if [ "${SWARM_GATE_SANDBOX:-}" = 1 ]; then
  exec "$@"
fi

os=$(uname -s)
available=1
why=
case $os in
  Darwin)
    if [ ! -x /usr/bin/sandbox-exec ]; then
      available=0
      why="/usr/bin/sandbox-exec is missing"
    fi
    ;;
  Linux)
    if ! command -v bwrap >/dev/null 2>&1; then
      available=0
      why="bwrap is not on PATH"
    fi
    ;;
  *)
    available=0
    why="no OS sandbox is supported on $os"
    ;;
esac

if [ "$available" = 0 ]; then
  if [ "${SWARM_GATE_SANDBOX_OPTIONAL:-}" = 1 ]; then
    echo "gate-sandbox: warning: $why; running the command unsandboxed (SWARM_GATE_SANDBOX_OPTIONAL=1)" >&2
    exec "$@"
  fi
  echo "gate-sandbox: $why, so the command cannot be sandboxed; set SWARM_GATE_SANDBOX_OPTIONAL=1 to run it unsandboxed" >&2
  exit 126
fi

# Newline-separated list of resolved writable directories. Each entry is the
# real path (pwd -P), because the sandbox matches real paths. A directory that
# does not exist is skipped.
unset CDPATH
writable=
resolved=

# add_writable NAME PATH: NAME is the variable PATH came from, for errors.
add_writable() {
  if [ ! -d "$2" ]; then
    return 0
  fi
  resolved=$(cd "$2" 2>/dev/null && pwd -P) || return 0
  case $resolved in
    *'\'*|*'"'*|*'
'*)
      echo "gate-sandbox: $1 names a directory whose path has a backslash, double quote or newline, which the sandbox profile cannot hold: $resolved" >&2
      exit 2
      ;;
  esac
  case $resolved in
    /|/dev|/dev/*|/tmp|/private/tmp|/private/var/folders|/var/tmp|/private/var/tmp)
      echo "gate-sandbox: refusing broad writable directory $1=$resolved" >&2
      exit 2 ;;
  esac
  writable="$writable$resolved
"
}

cwd=$(pwd -P)
add_writable PWD .
# Keep sibling runs, slots and cache state read-only even under TMPDIR.
scratch=$(mktemp -d "${TMPDIR:-/tmp}/swarm-gate.XXXXXXXX")
trap 'rm -rf -- "$scratch"' EXIT
add_writable TMPDIR "$scratch"
export TMPDIR="$resolved" TMP="$resolved" TEMP="$resolved"
if [ -n "${SWARM_SQLITE_DB:-}" ]; then
  add_writable SWARM_SQLITE_DB "$(dirname "$SWARM_SQLITE_DB")"
fi
if [ -n "${SWARM_DERIVED_DATA:-}" ]; then
  add_writable SWARM_DERIVED_DATA "$SWARM_DERIVED_DATA"
fi
if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  add_writable CARGO_TARGET_DIR "$CARGO_TARGET_DIR"
fi

# The Go fallback passes its output as an argument instead of SWARM_COV_OUT.
coverage=${SWARM_COV_OUT:-}
for arg in "$@"; do
  case $arg in
    -coverprofile=*/swarm-gocov-*/coverage.out) coverage=${arg#-coverprofile=} ;;
  esac
done
if [ "$os" = Linux ]; then
  # A bind mount needs an existing directory. Only the gate's private output
  # directories qualify, never the parent containing coordinator records.
  case ${SWARM_TEST_MANIFEST:-} in
    /*.tmp/test.manifest|*/outputs/manifest.jsonl)
      add_writable SWARM_TEST_MANIFEST "${SWARM_TEST_MANIFEST%/*}" ;;
  esac
  case $coverage in
    */swarm-pycov-*/hits.txt|*/swarm-gocov-*/coverage.out)
      add_writable coverage "${coverage%/*}" ;;
  esac
fi

old_ifs=$IFS
IFS=:
for entry in ${SWARM_GATE_SANDBOX_WRITE:-}; do
  if [ -n "$entry" ]; then
    add_writable SWARM_GATE_SANDBOX_WRITE "$entry"
  fi
done
IFS=$old_ifs

export SWARM_GATE_SANDBOX=1

if [ "$os" = Darwin ]; then
  # Reject unsafe strings before interpolating paths into SBPL.
  check_path() {
    case $1 in
      *'\'*|*'"'*|*'
'*) echo "gate-sandbox: invalid sandbox path: $1" >&2; exit 2 ;;
    esac
  }
  # Match real paths even for outputs that the gate has yet to create.
  resolve_leaf() {
    check_path "$1"
    parent=$(dirname "$1")
    if [ -d "$parent" ]; then parent=$(cd "$parent" && pwd -P); fi
    leaf="$parent/${1##*/}"
    check_path "$leaf"
  }
  profile='(version 1)
(deny default)
(allow process*)
(allow signal (target self))
(allow signal (target children))
(allow sysctl-read)
(allow pseudo-tty)
(allow mach-lookup (global-name "com.apple.system.logger") (global-name "com.apple.system.notification_center") (global-name "com.apple.system.opendirectoryd.libinfo"))
(allow file-read*)
(allow file-write* (literal "/dev/null") (literal "/dev/tty") (literal "/dev/zero") (literal "/dev/random") (literal "/dev/urandom") (subpath "/dev/fd"))
(allow network* (local ip) (remote ip))'
  profile="$profile
(allow network* (subpath \"$cwd\") (subpath \"$TMPDIR\"))"
  for socket in "${SWARM_BROKER_SOCK:-}" "${SWARM_TEST_SOCK:-}"; do
    [ -n "$socket" ] || continue
    resolve_leaf "$socket"
    profile="$profile
(allow network-outbound (remote unix-socket (path-literal \"$leaf\")))"
  done
  for output in "${SWARM_TEST_MANIFEST:-}" "${SWARM_RESULT_BUNDLE:-}" "$coverage"; do
    [ -n "$output" ] || continue
    resolve_leaf "$output"
    profile="$profile
(allow file-write* (subpath \"$leaf\"))"
  done
  old_ifs=$IFS
  IFS='
'
  for dir in $writable; do
    profile="$profile
(allow file-write* (subpath \"$dir\"))"
  done
  IFS=$old_ifs
  home=${HOME:?gate-sandbox requires HOME}
  case $home in
    /|'') echo "gate-sandbox: invalid HOME: $home" >&2; exit 2 ;;
    /*) ;;
    *) echo "gate-sandbox: HOME must be absolute: $home" >&2; exit 2 ;;
  esac
  for dir in "$home/.ssh" "$home/.aws" "$home/.gnupg" "$home/Library/Keychains" /Library/Keychains \
      "${GNUPGHOME:-}" "${AWS_SHARED_CREDENTIALS_FILE:-}" "${AWS_CONFIG_FILE:-}"; do
    [ -n "$dir" ] || continue
    if [ -d "$dir" ]; then
      dir=$(cd "$dir" && pwd -P)
    else
      resolve_leaf "$dir"
      dir=$leaf
    fi
    check_path "$dir"
    profile="$profile
(deny file-read* file-write* (subpath \"$dir\"))"
  done
  for dir in "$home/.cargo" "$home/.rustup" "${CARGO_HOME:-}" "${RUSTUP_HOME:-}"; do
    [ -n "$dir" ] || continue
    if [ -d "$dir" ]; then
      dir=$(cd "$dir" && pwd -P)
    else
      resolve_leaf "$dir"
      dir=$leaf
    fi
    check_path "$dir"
    profile="$profile
(deny file-write* (subpath \"$dir\"))"
  done
  /usr/bin/sandbox-exec -p "$profile" "$@"
  exit $?
fi

# Linux. Put the command last: its arguments are moved to the end of the
# argument list after the bwrap options, so that the list reads
#   bwrap <fixed options> <binds> --chdir DIR --die-with-parent -- <command>
count=$#
old_ifs=$IFS
IFS='
'
for dir in $writable; do
  set -- "$@" --bind "$dir" "$dir"
done
IFS=$old_ifs
set -- "$@" --unshare-ipc --unshare-uts --unshare-pid --new-session --chdir "$cwd" --die-with-parent --
moved=0
while [ "$moved" -lt "$count" ]; do
  first=$1
  shift
  set -- "$@" "$first"
  moved=$((moved + 1))
done
bwrap --ro-bind / / --dev /dev --proc /proc "$@"
