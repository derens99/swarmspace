# Replay benchmark

Each task is a historical commit's patch, applied independently to a shared
base. The harness then runs the same test command for each setup. It tests
integration separately by trying those patches in sequence on a disposable
Git worktree and recording textual Git conflicts.

```sh
cargo build -p swarm-cli
uv run python bench/replay/replay.py \
  --repo /path/to/repo --base <revision> --agents 5 --jobs 3 \
  --setups cold,warm,warm-sccache,apfs --test-cmd 'cargo test --locked' \
  --paths crates --work /tmp/swarm-replay
```

| Setup | Preparation |
| --- | --- |
| `cold` | Fresh Git worktree with a private build directory. Reference for test outcomes. |
| `warm` | One Git worktree per task, with its private build output prewarmed at the base revision. |
| `warm-sccache` | Prewarmed Git worktrees with a dedicated local sccache daemon and a shared compiler cache. Rust incremental compilation is disabled for this setup. |
| `apfs` | APFS clones of one pre-built file snapshot. Requires macOS and one APFS volume. |
| `overlay` | Linux overlayfs over one pre-built file snapshot. Requires root. |
| `shared` | Git worktrees pointed at one shared build output directory to check for cross-agent interference. |

The default setups are `cold,warm`. For an APFS or overlay run, build the CLI
first or supply `--swarm` to point at a binary. `warm-sccache` needs `sccache`
on PATH. Every benchmark invocation requires a new `--work` directory outside
the source repository. Logs and `results.json` stay there. Git worktrees, builds
and cache files live in disposable scratch space. If unmounting an overlay
fails, the harness retains scratch and creates a `cleanup-required` marker.

The results include setup and warmup wall time, patch and test time, reported
allocated blocks, test signatures, history conflict results, and cache stats.
Build CPU measures the test command and its reaped children. Compiler CPU in
the sccache daemon is outside that measure, so use wall time and cache stats
to compare that setup. APFS shared blocks count toward each tree's reported
size. The separate whole-volume delta can include unrelated activity.

The history probe selects non-merge commits whose patches apply independently
to the base. It then applies those patches with Git's three-way merge in
historical order, keeping successful applications. It reports merge
conflicts, other apply errors, and already-applied patches. The selection
filter and ordering affect the conflict rate. The test comparison measures
exit status and matched result lines. Choose `--result-regex` for your test
runner and account for flaky results.
