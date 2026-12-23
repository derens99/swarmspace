# Worker models on fixture-scale (2026-12-14)

One run per model of the 12-task `fixture-scale` workload, with everything
but the worker equal: six workers at a time, `--land --union=append-only
--train`, acceptance preflight on, no artificial gate delay, and the 14
held-out scoring cases. Swarm was the release build of `df93e90`. Raw record:
[models.json](models.json).

| | Haiku, medium effort | GPT-6 Luna, medium effort |
| --- | --- | --- |
| Runner | Claude Code, `haiku.sh` (`haiku` alias, not a pinned ID) | Codex CLI 0.177.4, ChatGPT login, `gpt-6-luna` |
| Tasks landed | 12 of 12 | 12 of 12 |
| Held-out cases passed | 14 of 14 | 14 of 14 |
| Wall | 145.4 s | 189.6 s |
| Agent time, median (min to max) | 23 s (11 to 118) | 45 s (25 to 146) |
| Gates | 13 | 14 |
| `.swarm/land` calls | 12 | 14 |
| Cost | $0.197 reported | not reported in USD; 3.02 M input tokens (2.79 M cached), 28 k output |

Both models landed and passed everything, so this run separates them only on
time: Haiku's median agent finished in about half the time and its arm took
44 s less. That is one run per model on a small Python fixture, with Haiku
first, so the time difference may be noise or order. The two runners also
differ in more than the model: different CLIs, tool permissions and sandboxes.
The Codex CLI reports tokens and no USD figure, so cost is not comparable.

Reproduce (a fresh directory outside the checkout each time):

```sh
cargo build --release -p swarm-cli
trial=$(mktemp -d)
uv run bench/protocols/assist_live.py models "$trial/work" "$trial/results"
```
