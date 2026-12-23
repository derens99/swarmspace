#!/usr/bin/env bash
# Replay three independent edits on a small Rust workspace.
set -euo pipefail

project=$(cd "$(dirname "$0")/../.." && pwd)
swarm=${SWARM_BIN:-"$project/target/debug/swarm"}
if [[ ! -x "$swarm" ]]; then
  echo "Build swarm with cargo build -p swarm-cli" >&2
  exit 1
fi
swarm=$(cd "$(dirname "$swarm")" && pwd)/$(basename "$swarm")

if [[ $(uname) == Darwin ]]; then
  setups=cold,warm,apfs
elif [[ $EUID == 0 ]]; then
  setups=cold,warm,overlay,shared
else
  setups=cold,warm
fi
scratch=$(mktemp -d "${1:-${TMPDIR:-/tmp}}/swarm-warm-base.XXXXXX")
scratch=$(cd "$scratch" && pwd)
echo "Probe directory: $scratch"
cd "$scratch"
# --- base project: 2 crates, real dependencies, 3 tests ---
mkdir -p base/core/src base/app/src && cd base && git init -q .
cat > Cargo.toml <<'T'
[workspace]
resolver = "2"
members = ["core", "app"]
T
cat > core/Cargo.toml <<'T'
[package]
name = "core_lib"
version = "0.1.0"
edition = "2021"
[dependencies]
regex = "1"
serde = { version = "1", features = ["derive"] }
serde_json = "1"
T
cat > core/src/lib.rs <<'T'
use regex::Regex;
use serde::{Deserialize, Serialize};
#[derive(Serialize, Deserialize, PartialEq, Debug)]
pub struct Item { pub name: String, pub n: u32 }
pub fn parse(s: &str) -> Option<Item> {
    let re = Regex::new(r"^(\w+)=(\d+)$").unwrap();
    let c = re.captures(s)?;
    Some(Item { name: c[1].to_string(), n: c[2].parse().ok()? })
}
pub fn to_json(i: &Item) -> String { serde_json::to_string(i).unwrap() }
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn parses() { assert_eq!(parse("a=1").unwrap().n, 1); }
    #[test] fn json() { assert!(to_json(&parse("a=1").unwrap()).contains("\"n\":1")); }
}
T
cat > app/Cargo.toml <<'T'
[package]
name = "app"
version = "0.1.0"
edition = "2021"
[dependencies]
core_lib = { path = "../core" }
clap = { version = "4", features = ["derive"] }
T
cat > app/src/main.rs <<'T'
use clap::Parser;
#[derive(Parser)]
struct Args { input: String }
fn main() { let a = Args::parse(); println!("{:?}", core_lib::parse(&a.input)); }
#[cfg(test)]
mod tests { #[test] fn smoke() { assert!(core_lib::parse("x=2").is_some()); } }
T
echo target > .gitignore
export GIT_AUTHOR_NAME=probe GIT_AUTHOR_EMAIL=probe@example.invalid
export GIT_COMMITTER_NAME=$GIT_AUTHOR_NAME GIT_COMMITTER_EMAIL=$GIT_AUTHOR_EMAIL
git add -A
git -c commit.gpgsign=false commit -qm base
base=$(git rev-parse HEAD)

# One test fails intentionally, so the result signature has a negative control.
sed 's/unwrap().n, 1);/unwrap().n, 999);/' core/src/lib.rs > core/src/edit
mv core/src/edit core/src/lib.rs
git -c commit.gpgsign=false commit -qam 'Break the parser test'
printf '\n// An independent edit in app.\n' >> app/src/main.rs
git -c commit.gpgsign=false commit -qam 'Edit app'
printf '# A toy workspace for the replay probe\n' > README.md
git add README.md
git -c commit.gpgsign=false commit -qm 'Add a README'

uv run python "$project/bench/replay/replay.py" \
  --repo "$scratch/base" --base "$base" --agents 3 --jobs 3 \
  --setups "${SWARM_PROBE_SETUPS:-$setups}" --test-cmd 'cargo test' \
  --swarm "$swarm" --work "$scratch/replay"
