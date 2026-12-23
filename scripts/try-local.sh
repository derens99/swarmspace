#!/bin/sh
# Run from the project root. Leave the partial run available for inspection.
set -eu
cargo build --locked -p swarm-cli
swarm=target/debug/swarm
lab=$(mktemp -d /tmp/swarm-local.XXXXXXXX)
echo "Scratch directory: $lab"
export SWARM_HOME="$lab/home"
git clone -q --no-local . "$lab/repo"
git -C "$lab/repo" remote remove origin
# This project's own swarm.toml is tuned for developing Swarmspace with itself
# (gate trains, warm slots, the full test suite as the gate). The scratch clone
# drops it, so the run below uses the defaults a new project starts with:
# serial landing, with each task's test output in <run-dir>/<agent>/test.log.
if [ -f "$lab/repo/swarm.toml" ]; then
  git -C "$lab/repo" rm -q swarm.toml
  git -C "$lab/repo" -c user.name=Swarmspace -c user.email=swarmspace@localhost \
    commit -q -m 'Use the default settings for the local exercise'
fi

cat > "$lab/intro.md" <<'EOF'
---
name: intro
accept: test -s docs/intro.md
---
Add a quick introduction in docs/intro.md.
EOF
cat > "$lab/guide.md" <<'EOF'
---
name: guide
accept: test -s docs/guide.md
---
Add a local guide in docs/guide.md.
EOF
cat > "$lab/index.md" <<'EOF'
---
name: index
depends_on: [intro, guide]
accept: grep -Fq '[Intro](docs/intro.md)' README.md && grep -Fq '[Guide](docs/guide.md)' README.md
---
Link both documents in README.md.
EOF

# A marker outside the checkout changes only the second worker's retry.
cat > "$lab/worker.sh" <<'EOF'
set -eu
cat >/dev/null
case "$SWARM_WORKER_ID" in
  agent-1) echo 'Local introduction' > docs/intro.md ;;
  agent-2)
    if test -f "$(dirname "$0")/retry"; then
      echo 'Local guide' > docs/guide.md
    else
      echo 'Local guide' > docs/typo.md
    fi ;;
  agent-3)
    test -s docs/intro.md
    test -s docs/guide.md
    echo '[Intro](docs/intro.md) · [Guide](docs/guide.md)' >> README.md ;;
esac
EOF

set -- "$lab/intro.md" "$lab/guide.md" "$lab/index.md"
"$swarm" plan "$lab/repo" "$@"
# Check the combined result separately from the compile gate and task checks.
final_check="grep -Fxq 'Local introduction' docs/intro.md &&
grep -Fxq 'Local guide' docs/guide.md &&
grep -Fxq '[Intro](docs/intro.md) · [Guide](docs/guide.md)' README.md &&
test ! -e docs/typo.md"
echo "Expect one task to land, one to fail its check and one to wait for a dependency."
status=0
"$swarm" run "$lab/repo" integration/docs "$lab/run" 'cargo check --locked --offline -q' \
  --jobs 2 --no-auto-merge --final-check "$final_check" "$@" -- sh "$lab/worker.sh" || status=$?
if [ "$status" != 1 ] || ! grep -q 'ACCEPTANCE CHECK FAILED' "$lab/run/agent-2/test.log"; then
  echo "Unexpected run outcome. Inspect $lab/run before continuing." >&2
  exit 1
fi

cat <<EOF

Inspect the partial result locally
  SWARM_HOME=$lab/home $swarm inspect $lab/repo --run $lab/run
  SWARM_HOME=$lab/home $swarm next $lab/repo --run $lab/run
  SWARM_HOME=$lab/home $swarm pr $lab/run
  cat $lab/run/agent-2/test.log
  git -C $lab/repo diff --stat HEAD integration/docs

Correct the scripted worker and retry the two unfinished tasks
  touch $lab/retry
  SWARM_HOME=$lab/home $swarm resume $lab/run --no-auto-merge

Review the resumed verdict and confirm the intro landed once
  SWARM_HOME=$lab/home $swarm inspect $lab/repo --run $lab/run-resume
  SWARM_HOME=$lab/home $swarm next $lab/repo --run $lab/run-resume
  git -C $lab/repo diff HEAD integration/docs-resume
  git -C $lab/repo log --oneline HEAD..integration/docs-resume

When finished, remove this scratch directory and its logs
  rm -r $lab
EOF
