#!/bin/sh
# Trusted by the coordinator. Run this copy from the source checkout against
# the candidate in the current directory, never the candidate's own script.
set -eu

collaboration_probe() (
    swarm=$1
    cd "$2"
    export SWARM_HOME="$PWD/home" PROBE_SIGNALS="$PWD/signals"
    mkdir "$SWARM_HOME" "$PROBE_SIGNALS"

    fail() { echo "self-host collaboration probe: $*" >&2; exit 1; }

    git init -q -b main repo
    echo fixture > repo/README
    git -C repo add README
    git -C repo commit -qm initial
    cat > frontend.md <<'TASK'
---
name: frontend
paths: [frontend.sh]
---
Display the user ID from the backend response.
TASK
    cat > backend.md <<'TASK'
---
name: backend
paths: [backend.sh]
---
Produce the user record and answer the frontend's field question.
TASK
    cat > worker.sh <<'RUNNER'
#!/bin/sh
set -eu
fail() { echo "collaboration worker $SWARM_WORKER_ID: $*" >&2; exit 1; }
wait_for() {
    retries=100
    while [ ! -f "$PROBE_SIGNALS/$1" ]; do
        [ "$retries" -gt 0 ] || fail "timed out waiting for $1"
        retries=$((retries - 1))
        sleep 0.1
    done
}

# Two atomic permits measure concurrent runner activity, independently of
# what the queue says it dispatched. Keep evidence of any excess after exit.
if mkdir "$PROBE_SIGNALS/job-1" 2>/dev/null; then
    permit="$PROBE_SIGNALS/job-1"
elif mkdir "$PROBE_SIGNALS/job-2" 2>/dev/null; then
    permit="$PROBE_SIGNALS/job-2"
else
    echo "$SWARM_WORKER_ID" >> "$PROBE_SIGNALS/job-overflow"
    fail "jobs bound exceeded (2)"
fi
trap 'rmdir "$permit"' EXIT
attempt=$SWARM_WORKER_ID
if [ -s .swarm/rescue.patch ]; then
    attempt="$attempt-resumed"
fi
mkdir "$PROBE_SIGNALS/start-$attempt" 2>/dev/null || {
    echo "$attempt" >> "$PROBE_SIGNALS/duplicate"
    fail "duplicate task attempt $attempt"
}

case "$attempt" in
    agent-1)
        question='Which field identifies the user?'
        sh .swarm/ask backend "$question"
        touch "$PROBE_SIGNALS/asked"
        wait_for answered
        mail=$(sh .swarm/inbox)
        field=$(printf '%s\n' "$mail" |
            awk '$3 == "reply" && $4 == "from" && $5 == "agent-2:" && $6 == "Use" { print $7 }')
        case "$field" in
            ''|*[!a-z_]*) fail "missing or invalid field in backend reply: $mail" ;;
        esac
        printf 'sh backend.sh | sh decode.sh %s\n' "$field" > frontend.sh
        revision=$(cat .swarm/plan-revision)
        printf '{"kind":"prerequisite","name":"decoder","reason":"The frontend needs a decoder to read the backend record","paths":["decode.sh"],"depends_on":[],"blocking":true,"revision":%s}\n' "$revision" > .swarm/proposal.json
        sh .swarm/propose .swarm/proposal.json
        ;;
    agent-2)
        wait_for asked
        mail=$(sh .swarm/inbox)
        question_id=$(printf '%s\n' "$mail" |
            awk '/^- [0-9]+ question from agent-1: Which field identifies the user\?$/ { print $2 }')
        [ -n "$question_id" ] || fail "targeted frontend question missing from backend inbox"
        cat > backend.sh <<'BACKEND'
printf 'user_id=42\n'
BACKEND
        sh .swarm/reply "$question_id" 'Use user_id'
        touch "$PROBE_SIGNALS/answered"
        ;;
    agent-3)
        cat > decode.sh <<'DECODER'
awk -F= -v field="$1" '$1 == field { print $2 }'
DECODER
        ;;
    agent-1-resumed)
        [ -f decode.sh ] || fail "resumed frontend before decoder landed"
        git apply .swarm/rescue.patch
        ;;
    *) fail "unexpected task attempt $attempt" ;;
esac
RUNNER

    status=0
    "$swarm" run repo integration/collaboration run true --collaboration adaptive \
        --jobs 2 --max-spawn 1 --timeout 20 --no-auto-merge --no-slots \
        --no-broker --no-governor --no-memory --protect-mode identity \
        frontend.md backend.md -- sh "$PWD/worker.sh" > run.log 2>&1 || status=$?
    if [ -f "$PROBE_SIGNALS/job-overflow" ]; then
        fail "jobs bound exceeded (2); excess workers: $(cat "$PROBE_SIGNALS/job-overflow")"
    fi
    if [ -f "$PROBE_SIGNALS/duplicate" ]; then
        fail "duplicate task attempts: $(cat "$PROBE_SIGNALS/duplicate")"
    fi
    if [ "$status" -ne 0 ]; then
        tail -20 run.log >&2
        fail "candidate run exited $status; check the question, reply and decoder prerequisite"
    fi

    # Read the committed components from Git and execute them together.
    mkdir combined
    for component in backend.sh decode.sh frontend.sh; do
        git -C repo show "integration/collaboration:$component" > "combined/$component" 2>/dev/null ||
            fail "integration/collaboration is missing $component"
        [ -s "combined/$component" ] || fail "integration/collaboration has an empty $component"
    done
    (cd combined && sh frontend.sh) > actual ||
        fail "could not run frontend.sh with backend.sh and decode.sh from integration/collaboration"
    printf '42\n' > expected
    cmp -s actual expected ||
        fail "expected frontend output '42' for field user_id on integration/collaboration; got '$(cat actual)'"

    set -- run/spawned/task-*.md
    [ "$#" -eq 1 ] && [ -f "$1" ] ||
        fail "spawn bound requires exactly one prerequisite task in run/spawned (decoder)"
    printf 'frontend\nbackend\ndecoder\n' > expected-tasks
    cmp -s run/task-names expected-tasks ||
        fail "expected exactly frontend, backend and decoder in run/task-names; check for missing or duplicate tasks"
    for attempt in agent-1 agent-2 agent-3 agent-1-resumed; do
        [ -d "$PROBE_SIGNALS/start-$attempt" ] || fail "missing task attempt $attempt"
    done
    set -- "$PROBE_SIGNALS"/start-*
    [ "$#" -eq 4 ] || fail "unexpected task attempts; expected frontend, backend, decoder and one frontend restart"
    echo "self-host check: collaboration produced the expected user ID within the jobs and spawn bounds"
)

# Strip checkout redirection inherited from the coordinator, and isolate Git
# configuration for both disposable repositories.
unset GIT_DIR GIT_WORK_TREE GIT_INDEX_FILE GIT_COMMON_DIR GIT_PREFIX GIT_NAMESPACE
unset GIT_OBJECT_DIRECTORY GIT_ALTERNATE_OBJECT_DIRECTORIES GIT_CONFIG_COUNT GIT_CONFIG_PARAMETERS
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_NAME=Probe GIT_AUTHOR_EMAIL=probe@localhost
export GIT_COMMITTER_NAME=Probe GIT_COMMITTER_EMAIL=probe@localhost

work=$(mktemp -d "${TMPDIR:-/tmp}/swarm-behavior.XXXXXXXX")
work=$(cd "$work" && pwd -P)
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM

# Integration tests pass Cargo's already-built CLI here.
if [ "${1:-}" = --collaboration-probe ]; then
    case "${2:-}" in
        /*) [ "$#" -eq 2 ] && [ -x "$2" ] || { echo "self-host check: expected an executable CLI at '$2'" >&2; exit 2; } ;;
        *) echo "self-host check: --collaboration-probe needs an absolute CLI path" >&2; exit 2 ;;
    esac
    collaboration_probe "$2" "$work"
    exit
fi

export SWARM_HOME="$work/home" CARGO_TARGET_DIR="$work/target"
mkdir -p "$SWARM_HOME"
cargo build --locked -q --bin swarm
swarm="$CARGO_TARGET_DIR/debug/swarm"

# The fixture uses a local stand-in for Codex and spends no model tokens.
cd "$work"
git init -q -b main repo
echo base > repo/base.txt
git -C repo add base.txt
git -C repo commit -qm initial
cat > task.md <<'TASK'
---
name: independent
accept_first: true
accept: test -f completed
---
Update base.txt and create completed.
TASK
cat > codex <<'RUNNER'
#!/bin/sh
set -eu
input=$(cat)
case "$input" in
    *"You are the integrator"*)
        case "$input" in
            *repair_targets_missing_acceptance*|*repair_keeps_compiler_feedback*) echo unrelated > feedback ;;
            *"ACCEPTANCE CHECK FAILED for agent-1"*) echo relevant > feedback ;;
            *) echo missing > feedback ;;
        esac
        touch completed
        ;;
    *)
        printf '%s\n' "$@" > args
        echo updated > base.txt ;;
esac
RUNNER
chmod 700 codex
"$swarm" plan repo task.md > plan
tier=$(awk '$1 == "effort:" { print $2 }' plan)
case "$tier" in
    low|medium|high|xhigh|max) ;;
    *) echo "self-host check: unexpected planned effort '$tier'" >&2; exit 1 ;;
esac
"$swarm" run repo integration/probe run true --train --repair --no-auto-merge \
    --jobs 1 --no-slots --no-broker --no-governor --gate-cache-dir cache \
    --protect-mode identity task.md -- "$work/codex" exec \
    -c 'web_search="disabled"' -c 'allow_login_shell=false' - > run.log 2>&1 || {
        tail -12 run.log >&2
        exit 1
    }
git -C repo show integration/probe:args > actual
git -C repo show integration/probe:feedback > feedback
status=0
if ! grep -Fxq "model_reasoning_effort=\"$tier\"" actual ||
    [ "$(grep -c '^model_reasoning_effort=' actual)" != 1 ] ||
    [ "$(tail -1 actual)" != "-" ]; then
    echo "self-host check: expected planned effort $tier exactly once before stdin alongside unrelated Codex settings" >&2
    status=1
else
    echo "self-host check: planned effort $tier preserved"
fi
if ! grep -Fxq relevant feedback; then
    echo "self-host check: repair prompt omitted the failed task or named unrelated tests" >&2
    status=1
else
    echo "self-host check: repair feedback identified the failed task"
fi
[ "$status" -eq 0 ] || exit "$status"
mkdir "$work/collaboration"
collaboration_probe "$swarm" "$work/collaboration"
