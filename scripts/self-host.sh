#!/bin/sh
# Develops Swarmspace with Swarmspace: runs the task files in selfhost/backlog/
# as one `swarm run` on this repository and, when every task lands and the
# checks pass, merges the result into local main.
#
# Usage:
#   sh scripts/self-host.sh --plan [task-file...]   preview with `swarm plan`
#   sh scripts/self-host.sh [task-file...]          run and integrate
#   sh scripts/self-host.sh --resume <run-dir>      retry a failed run and
#                                                   archive what landed
#
# With no task files, every *.md in selfhost/backlog/ is used.
#
# Environment:
#   SWARM_BIN               swarm executable (default: swarm on PATH). The
#                           installed release is used on purpose, so a broken
#                           working tree cannot break the tool that fixes it.
#                           The script prints which commit it was built
#                           from and how far behind HEAD that is.
#   SWARM_SELFHOST_RUNS     where run directories go (default:
#                           ${SWARM_HOME:-$HOME/.swarm}/selfhost)
#   SWARM_SELFHOST_JOBS     workers at once (default: 4)
#   SWARM_SELFHOST_RUNNER   worker runner: claude (default) or codex
#   SWARM_SELFHOST_MODEL    worker model (default: haiku for claude, CLI default
#                           for codex)
#   SWARM_SELFHOST_EFFORT   reasoning effort for workers (Claude defaults to
#                           medium; Codex leaves effort selection to the queue)
#   SWARM_SELFHOST_COST     cost cap for the whole run in USD (default: 14)
#   CLAUDE_BIN              Claude Code executable (default:
#                           $HOME/.claude/local/claude)
#   CODEX_BIN               Codex executable (default:
#                           ${CODEX_APP_RUNTIME_CLI_PATH:-codex})
#   SWARM_SELFHOST_FLAGS    extra `swarm run` options, split on spaces (for
#                           example: --no-broker)
#   SWARM_SELFHOST_MIN_FREE_GB  refuse a real run unless at least this many
#                           GiB are free on the filesystem of the run root
#                           (default: 20). `--plan` does not check.
#   SWARM_SELFHOST_SANDBOX  1 runs gate commands under scripts/gate-sandbox.sh
#                           (`--gate-wrapper`). Default 0, off. On macOS it
#                           has gated one real run and the project's own suite
#                           passes inside the wrapper; not yet run on Linux.
#
# The gate command, its timeout and the compile-only check come from
# swarm.toml. Nothing is pushed. On success the landed task files are moved to
# selfhost/landed/ in one commit; `--resume` does the same once the retry lands.

set -eu

ROOT="$(cd "$(dirname "$0")/.." && pwd -P)"
SWARM="${SWARM_BIN:-swarm}"
RUNS="${SWARM_SELFHOST_RUNS:-${SWARM_HOME:-$HOME/.swarm}/selfhost}"
JOBS="${SWARM_SELFHOST_JOBS:-4}"
RUNNER="${SWARM_SELFHOST_RUNNER:-claude}"
EFFORT="${SWARM_SELFHOST_EFFORT:-medium}"
CODEX_EFFORT_CONFIG=
if [ -n "${SWARM_SELFHOST_EFFORT:-}" ]; then
    # The quotes are TOML syntax inside a single Codex config argument.
    CODEX_EFFORT_CONFIG=$(printf 'model_reasoning_effort="%s"' "$SWARM_SELFHOST_EFFORT")
fi
COST="${SWARM_SELFHOST_COST:-14}"
CLAUDE="${CLAUDE_BIN:-$HOME/.claude/local/claude}"
CODEX="${CODEX_BIN:-${CODEX_APP_RUNTIME_CLI_PATH:-codex}}"
SLOTS_DIR="${SWARM_HOME:-$HOME/.swarm}/slots"

die() {
    printf 'self-host: %s\n' "$*" >&2
    exit 2
}

case "$RUNNER" in
claude)
    MODEL="${SWARM_SELFHOST_MODEL:-haiku}"
    ;;
codex)
    MODEL="${SWARM_SELFHOST_MODEL:-}"
    ;;
*)
    die "SWARM_SELFHOST_RUNNER must be claude or codex, not '$RUNNER'."
    ;;
esac

plan_only=0
if [ "${1:-}" = "--plan" ]; then
    plan_only=1
    shift
fi

# --resume <run-dir> retries a failed run with `swarm resume` and then archives
# the task files that landed. It takes no task files: the saved run options
# say what to run. Checked before anything else can fail.
resume_dir=
if [ "${1:-}" = "--resume" ]; then
    [ "$plan_only" -eq 0 ] || die "--plan and --resume cannot be used together."
    shift
    [ "$#" -ge 1 ] || die "--resume needs a run directory: sh scripts/self-host.sh --resume <run-dir>."
    resume_dir="$1"
    shift
    [ "$#" -eq 0 ] || die "--resume takes only a run directory, not task files; unexpected argument '$1'."
    [ -d "$resume_dir" ] || die "run directory '$resume_dir' is not a directory."
    [ -f "$resume_dir/run-manifest.tsv" ] ||
        die "run directory '$resume_dir' has no run-manifest.tsv. Pass the run directory that a run printed."
fi

command -v "$SWARM" >/dev/null 2>&1 ||
    die "swarm executable '$SWARM' was not found. Install it with: sh scripts/install.sh --from-source, or set SWARM_BIN."
[ -f "$ROOT/swarm.toml" ] ||
    die "$ROOT/swarm.toml is missing; it configures the gate. Restore it from Git or run swarm calibrate."

# Say which commit the installed swarm was built from. This only reports: an
# old binary is used on purpose, so it never stops the run.
report_swarm_build() {
    update="sh scripts/install.sh --from-source"
    built="$("$SWARM" --version 2>/dev/null |
        sed -n 's/^swarm [^ ]* (\([0-9a-f]\{7,40\}\))$/\1/p' | head -n 1)" || built=
    if [ -z "$built" ]; then
        printf 'self-host: could not tell which commit %s was built from; if it may be old, update it: %s\n' \
            "$SWARM" "$update" >&2
        return 0
    fi
    full="$(git -C "$ROOT" rev-parse --verify --quiet "$built^{commit}" 2>/dev/null)" || full=
    head_sha="$(git -C "$ROOT" rev-parse --verify --quiet HEAD 2>/dev/null)" || head_sha=
    if [ -n "$full" ] && [ "$full" = "$head_sha" ]; then
        printf 'self-host: %s was built from %s, the current HEAD.\n' "$SWARM" "$built" >&2
    elif [ -n "$full" ] && git -C "$ROOT" merge-base --is-ancestor "$full" HEAD 2>/dev/null; then
        behind="$(git -C "$ROOT" rev-list --count "$full..HEAD" 2>/dev/null)" || behind="some"
        printf 'self-host: %s was built from %s, %s commit(s) behind HEAD. To update it: %s\n' \
            "$SWARM" "$built" "$behind" "$update" >&2
    else
        printf 'self-host: %s was built from %s, which is not an ancestor of HEAD. To update it: %s\n' \
            "$SWARM" "$built" "$update" >&2
    fi
}
report_swarm_build

if [ "$#" -eq 0 ] && [ -z "$resume_dir" ]; then
    set -- "$ROOT"/selfhost/backlog/*.md
    [ -f "$1" ] || die "no task files in $ROOT/selfhost/backlog/. Add one or name task files on the command line."
fi
for task in "$@"; do
    [ -f "$task" ] || die "task file '$task' does not exist."
done

if [ "$plan_only" -eq 1 ]; then
    exec "$SWARM" plan "$ROOT" "$@"
fi

# Disk preflight. A run that starts on a nearly full disk has its gates fail
# with no space left, so measure first. This runs before the Claude and branch
# checks so that it can be tested in a worker checkout.
min_free_gb="${SWARM_SELFHOST_MIN_FREE_GB:-20}"
case "$min_free_gb" in
*[!0-9]*)
    die "SWARM_SELFHOST_MIN_FREE_GB must be a non-negative whole number of GiB, not '$min_free_gb'."
    ;;
esac
mkdir -p "$RUNS"
avail_kb="$(df -Pk "$RUNS" | tail -n 1 | awk '{ print $4 }')"
case "$avail_kb" in
'' | *[!0-9]*)
    die "could not read the free space of $RUNS from df (got '$avail_kb')."
    ;;
esac
free_gb=$((avail_kb / 1048576))
if [ "$free_gb" -lt "$min_free_gb" ]; then
    die "only $free_gb GiB is free under $RUNS, below the minimum of $min_free_gb GiB from SWARM_SELFHOST_MIN_FREE_GB. Free space with 'swarm slots prune --all', or remove old run directories under $RUNS, then run again."
fi

# Gate sandbox opt-in and the Claude Code check apply to a real run only;
# `swarm resume` restores the options the run was started with.
gate_wrapper=
if [ -z "$resume_dir" ]; then
    case "${SWARM_SELFHOST_SANDBOX:-0}" in
    0) ;;
    1)
        case "$ROOT" in
        *\'* | *\"* | *\ *)
            die "the checkout path '$ROOT' contains a quote or a space, so the gate wrapper path cannot be quoted safely. Move the checkout to a path without quotes or spaces, or leave SWARM_SELFHOST_SANDBOX unset."
            ;;
        esac
        gate_wrapper="sh $ROOT/scripts/gate-sandbox.sh"
        ;;
    *)
        die "SWARM_SELFHOST_SANDBOX must be 0 or 1, not '$SWARM_SELFHOST_SANDBOX'."
        ;;
    esac

    if [ "$RUNNER" = claude ]; then
        [ -x "$CLAUDE" ] || die "Claude Code executable '$CLAUDE' was not found. Set CLAUDE_BIN."
    else
        command -v "$CODEX" >/dev/null 2>&1 || [ -x "$CODEX" ] ||
            die "Codex executable '$CODEX' was not found. Set CODEX_BIN."
    fi
fi
branch_now="$(git -C "$ROOT" symbolic-ref --short -q HEAD || true)"
[ "$branch_now" = "main" ] ||
    die "the checkout is on '${branch_now:-a detached HEAD}', not main. Switch to main first."
[ -z "$(git -C "$ROOT" status --porcelain)" ] ||
    die "the checkout has uncommitted changes. Commit or stash them first; task files must be committed too."

# Use the coordinator's script even when a candidate changes its copy.
# Quote the absolute path for the shell that runs in the detached checkout.
probe="$ROOT/scripts/check-self-host.sh"
[ -f "$probe" ] && [ ! -L "$probe" ] || die "missing or symlinked behavioral check '$probe'."
escaped_probe=$(printf '%s' "$probe" | sed "s/'/'\\\\''/g")
final_check="sh '$escaped_probe'"

# archive_landed <run-label> [task-file...]
# Moves each task file that is directly in selfhost/backlog/ to selfhost/landed/
# with git mv, then makes one commit. Files elsewhere are left alone. Sets
# $moved to the number of files moved; makes no commit when it is 0.
archive_landed() {
    archive_label="$1"
    shift
    mkdir -p "$ROOT/selfhost/landed"
    moved=0
    for task in "$@"; do
        case "$(cd "$(dirname "$task")" && pwd -P)" in
        "$ROOT/selfhost/backlog")
            git -C "$ROOT" mv "selfhost/backlog/$(basename "$task")" "selfhost/landed/$(basename "$task")"
            moved=$((moved + 1))
            ;;
        esac
    done
    if [ "$moved" -gt 0 ]; then
        git -C "$ROOT" commit -q -m "Archive $moved landed self-host task(s) from run $archive_label"
    fi
}

if [ -n "$resume_dir" ]; then
    status=0
    resume_dir="$(cd "$resume_dir" && pwd -P)"
    recorded_repo="$(awk -F '\t' '$1 == "repo" { repo = $2 } END { print repo }' "$resume_dir/run-manifest.tsv")"
    [ "$recorded_repo" = "$ROOT" ] ||
        die "run directory '$resume_dir' belongs to '$recorded_repo', expected '$ROOT'."
    "$SWARM" resume "$resume_dir" --auto-merge --final-check "$final_check" || status=$?
    if [ "$status" -ne 0 ]; then
        printf 'self-host: swarm resume exited %s. Nothing was archived.\n' "$status" >&2
        exit "$status"
    fi
    # A run with no pending tasks can exit successfully without merging.
    # Archive only when this retry actually put its publication on main.
    results="$resume_dir-resume/results.tsv"
    tip=
    if [ -f "$results" ]; then
        tip="$(awk -F '\t' '$1 == "# published" || $1 == "# noop" { tip = $3 } END { print tip }' "$results")"
    fi
    case "$tip" in
        ''|*[!0-9a-f]*) die "no published tip in '$results'. Check the run with swarm next. Nothing was archived." ;;
    esac
    git -C "$ROOT" merge-base --is-ancestor "$tip" refs/heads/main ||
        die "retry tip '$tip' is not on main. Nothing was archived."
    # Every task listed in the run's manifest that is still a file gets the
    # same treatment as a normal run. Files already archived are skipped.
    set --
    while IFS='	' read -r manifest_kind manifest_path || [ -n "$manifest_kind" ]; do
        if [ "$manifest_kind" = "task" ] && [ -f "$manifest_path" ]; then
            set -- "$@" "$manifest_path"
        fi
    done < "$resume_dir/run-manifest.tsv"
    archive_landed "$(basename "$resume_dir")" "$@"
    printf 'self-host: done. Review with: git log --stat -%s, then rerun the three checks in AGENTS.md.\n' "$((moved + 1))"
    exit 0
fi

stamp="$(date +%Y%m%d-%H%M%S)"
run_dir="$RUNS/$stamp"
branch="integration/selfhost-$stamp"
mkdir -p "$RUNS"

printf 'self-host: %s task(s), %s worker(s) at once, runner %s, model %s\n' "$#" "$JOBS" "$RUNNER" "${MODEL:-CLI default}"
printf 'self-host: run directory %s\n' "$run_dir"
printf 'self-host: watch with: %s viz %s --serve\n' "$SWARM" "$run_dir"

status=0
if [ "$RUNNER" = codex ]; then
    "$SWARM" run "$ROOT" "$branch" "$run_dir" \
        --train --max-train-size 4 --repair --union=append-only --warm-workers \
        --gate-cache \
        --jobs "$JOBS" --timeout 2400 --max-cost-usd "$COST" --auto-merge --final-check "$final_check" \
        ${gate_wrapper:+--gate-wrapper "$gate_wrapper"} \
        ${SWARM_SELFHOST_FLAGS:-} \
        "$@" -- \
        "$CODEX" -a never exec --skip-git-repo-check --ignore-user-config \
        --ignore-rules --ephemeral --json --disable multi_agent \
        --disable multi_agent_v2 ${MODEL:+-m "$MODEL"} \
        ${CODEX_EFFORT_CONFIG:+-c "$CODEX_EFFORT_CONFIG"} -c 'web_search="disabled"' \
        -c 'allow_login_shell=false' --sandbox workspace-write \
        --add-dir "$SLOTS_DIR" - || status=$?
else
    "$SWARM" run "$ROOT" "$branch" "$run_dir" \
        --train --max-train-size 4 --repair --union=append-only --warm-workers \
        --gate-cache \
        --jobs "$JOBS" --timeout 2400 --max-cost-usd "$COST" --auto-merge --final-check "$final_check" \
        ${gate_wrapper:+--gate-wrapper "$gate_wrapper"} \
        ${SWARM_SELFHOST_FLAGS:-} \
        "$@" -- \
        env DISABLE_AUTOUPDATER=1 "$CLAUDE" -p --model "$MODEL" --effort "$EFFORT" \
        --permission-mode acceptEdits --strict-mcp-config --max-budget-usd 1.5 \
        --output-format json --allowedTools Read Edit Write Glob Grep \
        'Bash(cargo *)' 'Bash(sh .swarm/*)' 'Bash(sh scripts/*)' 'Bash(sh -n *)' \
        'Bash(git *)' 'Bash(grep *)' 'Bash(ls *)' 'Bash(mktemp *)' || status=$?
fi

if [ "$status" -ne 0 ]; then
    printf 'self-host: the run exited %s. Nothing was archived.\n' "$status" >&2
    printf 'self-host: see what happened: %s next %s --run %s\n' "$SWARM" "$ROOT" "$run_dir" >&2
    printf 'self-host: retry what did not land, then archive what landed: sh scripts/self-host.sh --resume %s\n' "$run_dir" >&2
    exit "$status"
fi

# Every task landed and main moved. Archive the task files that came from the
# backlog so the next run does not repeat them.
archive_landed "$stamp" "$@"
printf 'self-host: done. Review with: git log --stat -%s, then rerun the three checks in AGENTS.md.\n' "$(($# + 1))"
