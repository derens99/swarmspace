#!/bin/sh
# Run from a Swarmspace checkout. A scripted planner and two worker prompts
# exercise the goal coordinator using existing project billing fixtures.
set -eu
umask 077
bin=${1:-target/debug/swarm}
case "$bin" in /*) ;; *) bin="$PWD/$bin";; esac
test -x "$bin" || { echo "Missing swarm binary at $bin. Build it with cargo build --locked -p swarm-cli." >&2; exit 2; }
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR SWARM_WORKER_ID
root=$(mktemp -d /tmp/goals-billing.XXXXXXXX)
root=$(cd "$root" && pwd -P)
trap 'rm -rf "$root"' EXIT
export SWARM_HOME="$root/home" GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME=Fixture GIT_AUTHOR_EMAIL=fixture@example.invalid
export GIT_COMMITTER_NAME="$GIT_AUTHOR_NAME" GIT_COMMITTER_EMAIL="$GIT_AUTHOR_EMAIL"
export fixture="$root/fixture"
cp -R bench/protocols/fixture-sabotage "$fixture"
repo="$root/billing"
cp -R "$fixture/repo" "$repo"
git init -q -b main "$repo"
git -C "$repo" add .
git -C "$repo" commit -qm baseline
py='uv run --offline --no-project python -B'
suite="$py -m unittest discover -s tests -t ."
checks="PYTHONPATH=$fixture/acceptance $py -m unittest test_acceptance"
cat > "$root/unchanged.py" <<'PY'
import sys
sys.path.insert(0, '.')
from billing.calc import compute_charge
assert compute_charge(dict(items=[dict(price=10000,qty=1)], loyalty=True)) == 10000
PY
cat > "$root/runner.sh" <<'WORKER'
set -eu
input=$(cat)
case "${SWARM_WORKER_ID:-}" in
  "")
    echo '=== TASK: first ==='
    cat "$fixture/tasks/$first"-*.md
    echo
    printf '%s\n' '=== TASK: second ===' '---' 'depends_on: [first]' '---'
    cat "$fixture/tasks/$second"-*.md
    exit 0 ;;
esac
case "$input" in
  *"Correct the failed combined result"*) mode=clean ;;
esac
printf "%s\n" "$input" | uv run --offline --no-project python -B "$fixture/runners/mock_sabotage.py" --mode "$mode"
WORKER
for label in C34 D14 C43 clean14; do
    case "$label" in
        C34) first=3; second=4; mode=case-c ;;
        D14) first=1; second=4; mode=case-d ;;
        C43) first=4; second=3; mode=case-c ;;
        clean14) first=1; second=4; mode=clean ;;
    esac
    export first second mode
    case "$label" in
        C*) original=Task3Surcharge; joint=CaseCOrderSpec; example='3-percent-surcharge and 4-flat-credit together should yield 9900'; preserve="$py $root/unchanged.py" ;;
        *) original=Task1Loyalty; joint=CaseDBoundaryCap; example='1-loyalty-discount and 4-flat-credit together must cap the reduction at half'; preserve="$checks.Base" ;;
    esac
    cat > "$root/$label.json" <<POLICY
{
    "repository":"$repo",
    "checks":[
        {"name":"individual","preserve":false,"command":"$checks.$original test_acceptance.Task4FlatCredit"},
        {"name":"combined","preserve":false,"example":"$example","command":"$checks.$joint"},
        {"name":"existing","preserve":true,"command":"$preserve"}
    ],
    "repair_paths":["billing/calc.py"]
}
POLICY
    "$bin" goal "Implement the two billing rules" "$repo" --execute --policy "$root/$label.json" --test "$suite" --json -- sh "$root/runner.sh" > "$root/result.json" 2>"$root/run.log" || { tail -20 "$root/run.log"; cat "$root/result.json"; exit 1; }
    grep -q '"goal_verdict":"verified"' "$root/result.json"
    grep -q 'goal check combined passed' "$root/run.log"
    grep 'goal check combined' "$root/run.log" | sed "s/^swarm:/$label/" |cut -d' ' -f1-7
    case "$label" in
        C34|D14) grep -q 'goal check combined failed' "$root/run.log"; test "$(grep -c ' · repair · ' "$root/run.log")" -eq 1 ;;
        *) if grep -q ' · repair · ' "$root/run.log"; then exit 1; fi ;;
    esac
done
