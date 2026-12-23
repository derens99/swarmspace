# Live Sol 6.2 pilot on Boltons

Five workers ran in each of two successive arms. Both used Boltons 26.1.0 at `1d525271754ed7aea7f2347ed16ddbcedb1097a3` and the first five tasks in the shared manifest. Both published five changes and passed their full visible test suites. The same traceback-anchor case failed the independent upstream checks in both arms. [Boltons task manifest](../../../real-repo/boltons.json)

| Arm | Landed / submitted | Held-out tasks passed | Full published suite | Gate runs | Wall | Slowest worker | Max queue wait |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Serial | 5 / 5 | 4 / 5 | 460 passed | 6 | 244.535 s | 238.804 s | 1.795 s |
| Train and warm workers | 5 / 5 | 4 / 5 | 458 passed | 6 | 155.108 s | 149.248 s | 9.914 s |

Both arms recorded zero conflicts and rejections. They made the same number of gate runs, and the 89.556 s change in the slowest worker's time exceeded the 89.427 s wall-clock difference. Separate model samples, sequential arm order, and overlapping host activity prevent attributing the wall difference to the queue strategy. One pair was run at five workers. [Serial run summary](simple/summary.json) · [Train run summary](train/summary.json)

Both arms passed the backoff, pluralization, Pearson classification, and timezone-fold oracles. Both preserved anchor rendering in the indented traceback case. The failing normal traceback case expected `source_line_anchor` to contain six leading spaces after dedenting it relative to the stored source line. Both live implementations stored ten. The task wording described alignment relative to the normalized traceback and did not explicitly say to subtract the source-line indentation. The scoring checks include a negative control with the original baseline and a positive control with the upstream source changes. The controls scored 0/5 and 5/5 respectively. [Serial score](simple/score.json) · [Train score](train/score.json)

| Arm | Input tokens | Cached input tokens | Output tokens | Reasoning output tokens | USD |
| --- | ---: | ---: | ---: | ---: | --- |
| Serial | 1,752,587 | 1,531,392 | 22,056 | 8,617 | Unreported |
| Train and warm workers | 1,499,488 | 1,322,752 | 16,152 | 6,097 | Unreported |

The CLI reported one completed turn per worker. Cached input and reasoning output are included in their respective totals. The runner requested `gpt-6.2-sol` with `high` reasoning for all ten workers and verified existing ChatGPT authentication with API key variables unset. The recorded usage events expose token counts. [Serial worker usage](simple/usage.json) · [Train worker usage](train/usage.json)

## Reproduce

- The pilot used a release build from Swarm commit `3b90d8099eb9c3c3d96da186f27c27b0d90fbcbc` (SHA-256 `5c6804ab3d08607492c80889da5b91cdacae5472e8bd30758a18ae0677465f8f`). The bundled Codex CLI was `0.174.0-alpha.17` (SHA-256 `fc619f029971ada5ad68194b4fef0155f84d08d24378d8e07fde30ebf240ca30`). The host was arm64 macOS 27.2. The pinned environment used uv 0.13.9, Python 3.12.16, pytest 8.4.2 and tzdata 2026.6. [Environment lock](environment.uv.lock) and [project file](environment.pyproject.toml). They are a record of the environment the pilot ran in, named so that nothing installs from them; pytest 8.4.2 has a known temporary-directory advisory fixed in 9.0.3, and the current instructions use pytest 9.2.0.
- Use separate shallow scratch repositories at the pinned Boltons commit, each with no Git remote and a separate `SWARM_HOME`. Run five jobs with `--timeout 480 --test-timeout 60 --no-memory` and pass `01-backoff.md` through `05-timezone.md` in that order. Add `--train --max-train-size 4 --warm-workers` for the train arm. The runner requires `PILOT_UV_PROJECT` pointing at the locked environment and `PILOT_DENY_PATHS_TOML` listing the reference checkout, hidden tests and other arm as denied paths. [Archived runner](runner-used.sh) · [Task prompts](../../../real-repo/tasks/boltons)
- The gate command was `PYTEST_DISABLE_PLUGIN_AUTOLOAD=1 uv --no-cache run --project "$PILOT_UV_PROJECT" --offline --no-sync python -B -m pytest -q -p no:cacheprovider --deselect=tests/test_tbutils_parsed_exc.py::test_parsed_exc_with_anchor tests`. The baseline's version of this one existing test requires dropping the anchors that task B03 adds. Full published-suite checks include the worker's version of the test, and the independent check overlays the upstream version onto the baseline test files. The archived worker suggestion used pytest `--ignore` on the localhost socket tests. That skip failed under the checkout layout and workers diagnosed the sandbox failures. The current runner uses explicit `--deselect` for the two socket cases. Queue gates still run those tests. [Current runner](../../../real-repo/codex-sol-runner.sh) · [Independent scorer](../../../real-repo/score-live.py)
- The original per-worker base-to-submission patches are archived by arm. Their SHA-256 digests and the raw agent log digests are in `usage.json`. Published tips are in `score.json`. [Serial submissions](simple/submissions) · [Train submissions](train/submissions)

## Final candidate replay

The frozen final candidate replayed both sets of five worker patches using the same train flags and visible gate. Each replay landed all five patches, ran three gates and passed its full published suite. Each published Git tree ID matched the corresponding live run exactly. The independent scorer again passed four of the five tasks for each tree and identified the same B03 anchor field mismatch. Each replay's five workers applied patches locally and finished in under a quarter-second individually, producing a different completion pattern from live coding. The replay exercised candidate integration and used no model calls. [Replay runner](replay-submission.sh)

| Worker patches | Landed | Gate runs | Wall | Published tree ID | Held-out score |
| --- | ---: | ---: | ---: | --- | ---: |
| Serial live arm | 5 / 5 | 3 | 14.477 s | `2cff73eefbb229a7e8b40ce8954dc46c90b341af` | 4 / 5 |
| Train live arm | 5 / 5 | 3 | 11.712 s | `815a0857a34e403ddc3281cb3ec8d1281b954fe3` | 4 / 5 |

The candidate binary SHA-256 was `b1e18812ed784c174e20d1ddaff688a1138ae8b7c13ae196569c89c5627db7cc`. Its Rust source SHA-256 was `68c5f79b256adcca32e815e021e885efcc28285e4858b8e29e47e3041a0ba370`. [Serial-patch replay summary](candidate-simple/summary.json) · [Serial-patch replay score](candidate-simple/score.json) · [Train-patch replay summary](candidate-train/summary.json) · [Train-patch replay score](candidate-train/score.json)
