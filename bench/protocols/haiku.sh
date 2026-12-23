#!/bin/sh
# Runner for `swarm run` and lab.py: one headless Claude Code agent, prompt on stdin.
# Override with SWARM_MODEL / SWARM_EFFORT / CLAUDE.
# NOTE: the default model `haiku` is a floating alias, not a pinned model ID.
# Results are only reproducible when SWARM_MODEL is set to a pinned model ID;
# record the exact ID with any result you archive.
claude_bin=${CLAUDE:-$(command -v claude || echo "$HOME/.claude/local/claude")}
# A short headless run can exit while the CLI's background self-update is
# still installing, which leaves the install broken. Keep workers from updating.
export DISABLE_AUTOUPDATER=1
exec "$claude_bin" -p \
  --model "${SWARM_MODEL:-haiku}" --effort "${SWARM_EFFORT:-medium}" \
  --permission-mode acceptEdits --strict-mcp-config --max-budget-usd 1 \
  --output-format json \
  --allowedTools Read Edit Write Glob Grep \
    "Bash(python3 *)" "Bash(ls *)" "Bash(cat *)" "Bash(mkdir *)" \
    "Bash(sh .swarm/land*)" "Bash(sh .swarm/sync*)" "Bash(cargo *)" \
    "Bash(sh .swarm/check*)" "Bash(sh .swarm/accept*)" "Bash(sh .swarm/note*)" "Bash(sh .swarm/spawn*)" \
    "Bash(sh .swarm/blocked-on*)" "Bash(git apply*)" \
    "Bash(git status*)" "Bash(git diff*)" "Bash(git mv *)" "Bash(git rm *)" \
    "Bash(git log*)" "Bash(git grep*)" "Bash(git ls-files*)" "Bash(git rev-parse*)" \
    "Bash(echo *)" "Bash(grep *)" "Bash(tail *)" "Bash(head *)" "Bash(find *)" \
    "Bash(pwd)" "Bash(test *)"
