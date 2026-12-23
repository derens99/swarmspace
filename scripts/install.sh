#!/bin/sh
# Installs the `swarm` binary from a GitHub release, or builds it from source.
set -eu

REPO="derens99/swarmspace"
REPO_URL="https://github.com/$REPO"
version=""
install_dir=""
from_source=0
tmp=""

usage() {
  cat <<USAGE
Usage: install.sh [--version <tag>] [--dir <install-dir>] [--from-source]

  --version <tag>   Release tag to install, such as v0.0.1 (default: latest)
  --dir <dir>       Install directory (default: \$HOME/.local/bin)
  --from-source     Build with cargo instead of downloading a release
  -h, --help        Show this help
USAGE
}

die() {
  echo "install.sh: $*" >&2
  exit 1
}

need() {
  command -v "$1" >/dev/null 2>&1 || die "required command not found: $1"
}

cleanup() {
  if [ -n "$tmp" ]; then
    rm -rf -- "$tmp"
  fi
}

detect_target() {
  os=$(uname -s)
  arch=$(uname -m)
  case "$os:$arch" in
    Darwin:arm64) echo aarch64-apple-darwin ;;
    Darwin:x86_64) echo x86_64-apple-darwin ;;
    Linux:x86_64) echo x86_64-unknown-linux-gnu ;;
    *) die "no prebuilt binary for $os $arch; try --from-source" ;;
  esac
}

fetch_release_file() {
  name=$1
  if curl --proto '=https' --tlsv1.2 -fsL -o "$tmp/$name" "$REPO_URL/releases/download/$version/$name"; then
    return
  fi
  if command -v gh >/dev/null 2>&1 && gh release download "$version" \
    --repo "github.com/$REPO" --pattern "$name" --output "$tmp/$name" --clobber; then
    return
  fi
  die "could not download $name for $version; use gh auth login for a private repository"
}

latest_version() {
  if url=$(curl --proto '=https' --tlsv1.2 -fsL -o /dev/null -w '%{url_effective}' \
    "$REPO_URL/releases/latest"); then
    case "$url" in
      "$REPO_URL"/releases/tag/*) echo "${url##*/}"; return ;;
    esac
  fi
  if command -v gh >/dev/null 2>&1 &&
    tag=$(gh api --hostname github.com "repos/$REPO/releases/latest" --jq '.tag_name // empty') &&
    [ -n "$tag" ]; then
    echo "$tag"
    return
  fi
  die "no published release found; use gh auth login for a private repository or try --from-source"
}

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | awk '{print $1}'
  elif command -v shasum >/dev/null 2>&1; then
    shasum -a 256 "$1" | awk '{print $1}'
  else
    die "need sha256sum or shasum to verify the download"
  fi
}

# Copy beside the destination, then rename, so a running binary is never
# overwritten in place.
install_binary() {
  mkdir -p "$install_dir"
  staged="$install_dir/.swarm.tmp.$$"
  cp "$1" "$staged"
  chmod 755 "$staged"
  mv -f "$staged" "$install_dir/swarm"
}

download_release() {
  need curl
  need tar
  target=$(detect_target)
  if [ -z "$version" ]; then
    version=$(latest_version)
  fi
  archive="swarm-$version-$target.tar.gz"

  echo "Downloading $archive"
  fetch_release_file "$archive"
  fetch_release_file SHA256SUMS.txt

  expected=$(awk -v name="$archive" '$2 == name || $2 == "*" name {print $1}' "$tmp/SHA256SUMS.txt")
  [ -n "$expected" ] || die "$archive is not listed in SHA256SUMS.txt"
  actual=$(sha256_of "$tmp/$archive")
  [ "$expected" = "$actual" ] || die "checksum mismatch for $archive"

  mkdir "$tmp/unpacked"
  tar -xzf "$tmp/$archive" -C "$tmp/unpacked"
  [ -f "$tmp/unpacked/swarm" ] || die "$archive does not contain swarm"
  install_binary "$tmp/unpacked/swarm"
}

build_from_source() {
  need cargo
  # Use the surrounding checkout when run as a file from one, unless a tag was asked for.
  repo=""
  if [ -z "$version" ] && [ -f "$0" ]; then
    candidate=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
    if [ -f "$candidate/crates/swarm-cli/Cargo.toml" ]; then
      repo=$candidate
    fi
  fi

  if [ -n "$repo" ]; then
    echo "Building swarm from $repo"
    # Run inside the checkout so its rust-toolchain.toml applies.
    (cd "$repo" && cargo build --release --locked -p swarm-cli --target-dir "$repo/target")
    install_binary "$repo/target/release/swarm"
  else
    echo "Building swarm from $REPO_URL"
    if [ -n "$version" ]; then
      cargo install --locked --git "$REPO_URL" --tag "$version" --root "$tmp/root" swarm-cli
    else
      cargo install --locked --git "$REPO_URL" --root "$tmp/root" swarm-cli
    fi
    install_binary "$tmp/root/bin/swarm"
  fi
}

main() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --version)
        [ $# -ge 2 ] && [ -n "$2" ] || die "--version needs a tag"
        version=$2
        shift 2
        ;;
      --dir)
        [ $# -ge 2 ] && [ -n "$2" ] || die "--dir needs a directory"
        install_dir=$2
        shift 2
        ;;
      --from-source)
        from_source=1
        shift
        ;;
      -h | --help)
        usage
        exit 0
        ;;
      *)
        usage >&2
        die "unknown argument: $1"
        ;;
    esac
  done

  if [ -z "$install_dir" ]; then
    [ -n "${HOME:-}" ] || die "HOME is not set; pass --dir"
    install_dir="$HOME/.local/bin"
  fi

  trap cleanup EXIT
  trap 'exit 1' HUP INT TERM
  tmp=$(mktemp -d "${TMPDIR:-/tmp}/swarm-install.XXXXXX")

  if [ "$from_source" -eq 1 ]; then
    build_from_source
  else
    download_release
  fi

  echo "Installed swarm to $install_dir/swarm"
  case ":${PATH:-}:" in
    *":$install_dir:"*) ;;
    *)
      echo "$install_dir is not on your PATH. Add this to your shell profile:"
      echo "  export PATH=\"$install_dir:\$PATH\""
      ;;
  esac
}

# Everything runs from main so a truncated `curl | sh` download does nothing.
main "$@"
