# Protocol lab

Compares ways of integrating concurrent agents' work on a task set built to
collide. The [fixture](fixture/repo) is a small Python CLI with one command
registry, one help string, one README table and one test file. Four of the
six [tasks](fixture/tasks) each add a command, so they all append to the same
lines. Task 5 renames a helper that every command calls, and task 6 adds a
module that calls that helper, so those two merge cleanly with the others and
then fail tests. Agents never see the [held-out checks](fixture/acceptance),
which score each task on the final branch.

[Luna challenge](../results/2026-12-18/luna-challenge/README.md) uses
`luna_challenge.py` and `challenge_probe.py` to compare four-call
self-review with two competing repairs and independently checked properties.
The [20-task comparison](../results/2026-12-18/luna-challenge20/README.md)
uses `luna_challenge20.py` and `boltons_probe.py` to cover every Boltons
issue, freeze both arms and grade the selected patches on identical cases.

## Historical configurations

The following active drivers preserve comparisons using features removed by
design 0003. They require an explicit **swarm 0.3.0** binary for these runs:

| Driver | Historical configuration |
| --- | --- |
| `repeat.py` / `lab.py` | `batch` (also in the default arms) and `hedge`; forwarded retired flags are checked too. Select retained arms explicitly for current binaries. |
| `collaboration.py`, `coordination_pilot.py` | Standalone `--notes`, including the dynamic arm. |
| `assist_live.py trap` | Standalone `--notes` plus memory. Use 0.3.0 at `target/release/swarm`. |
| `collective.py`, `collective_timing.py` | Collective and experiment goal policies, including validation and challenge arms that also use experiment policies. The solo and plain arms remain available. |
| `../run_2026_12_17_validation.py` | Sharded scale and live notes/hedge trials; pass `--swarm` and an `--out` outside the archive. |

`--batch` waited for every worker; `--train` can start early and is a
different comparison. Gate lanes do not reproduce module sharding, and
collaboration messages are not standalone notes. Daemon execution and
automatic hedge/rescue have no equivalent in these drivers. Keep each arm's
name and flags when reproducing historical results, and write new results
outside `bench/results`.

## Protocols

| Protocol | What changes |
| --- | --- |
| Plain | `swarm run` today: serial cherry-pick, reject on conflict or red tests. |
| Union | A textual conflict is resolved by keeping both sides' lines (`git merge-file --union`). No agent. |
| Repair | On a conflict or red tests, one agent gets the half-applied checkout, the task text and the failure, and fixes it in place. |
| Pave | Before the swarm starts, one agent reads the whole task set and restructures the repository so the tasks land in separate files, then writes `CONTRIBUTING.md` for the workers. |

## Results, 2026-12-08

One run per arm, Claude Haiku at medium effort, six workers at once. The four
flat arms integrate the same six submissions, so they differ only in the
integration rule. Submissions were integrated in task order. The plain, union
and paved arms were also integrated in reverse order.

| Arm | Agent runs | Landed | Tasks correct on the final branch |
| --- | --- | --- | --- |
| Flat, plain | 6 | 2 of 6 | 2 |
| Flat, union | 6 | 5 of 6 | 5 |
| Flat, plain + repair | 6 + 5 repairs | 6 of 6 | 6 |
| Flat, union + repair | 6 + 2 repairs | 6 of 6 | 6 |
| Paved, plain | 1 pave + 6 | 6 of 6 | 6 on behaviour, 2 with the README check |

- Plain and union gave the same counts in both orders. The paved arm landed
  six of six with no conflict in both orders.
- Union merged every registry conflict correctly here. It dropped the blank
  lines between the appended functions, which a formatter would restore. It
  rejected the rename, which is a semantic conflict.
- Every repair passed the test gate and the held-out checks on the first
  attempt. A repair took 11–18 seconds, about the same as a worker run. Repairs
  run one at a time on the integration checkout, so five repairs made the
  plain + repair queue roughly as slow as running the tasks serially.
- The pave agent took 96 seconds. Besides one file per command, it put the
  helper behind a wrapper module, so the rename touched three files and no
  longer broke the commands or the stats module. The semantic conflict
  disappeared without a repair.
- The pave agent also deleted the README command table and told workers not to
  edit the README. All four command workers obeyed `CONTRIBUTING.md` over
  their task text, so the README rows the tasks asked for are missing. Paving
  can silently change what the tasks deliver, and a pave step needs its own
  check that the task requirements still hold.

Limits: one run per arm, a toy fixture designed to conflict, and task order
standing in for arrival order. Agent runs counted here are subagents of a
Claude Code session working in staged clones, at 55–63 thousand tokens each
including session overhead.

## End to end through `swarm run`

`swarm run --union --repair` with [haiku.sh](haiku.sh) as the runner, six
headless Haiku workers on the same fixture, one run:

| Landed | Tasks correct | Conflicts | By union | Repairs | Wall | Reported cost |
| --- | --- | --- | --- | --- | --- | --- |
| 6 of 6 | 6 | 4 | 4 | 1 | 48.7 s | $0.056 |

Workers took 11–18 seconds. The rename arrived last, hit a conflict that union
resolved, then failed the gate, and one 28.7-second repair fixed it. That
repair was over half the wall time. Replaying the earlier stored submissions
through `swarm run --union` alone matched the union row above: five landed and
the rename failed the gate.

### Pave, headless

`lab.py pave` with `haiku.sh`, then the same `swarm run --union --repair`. One
run per row. [pave.md](pave.md) is the original prompt.
[pave-strict.md](pave-strict.md) adds that every deliverable a task asks for
must stay deliverable in the same place, and that a shared listing must be
kept and generated or assembled, with a test.

| Arm | Pave | Swarm wall | Conflicts | Repairs | Landed | Tasks correct | Reported cost |
| --- | --- | --- | --- | --- | --- | --- | --- |
| No pave | — | 48.7 s | 4, all by union | 1 | 6 of 6 | 6 | $0.056 |
| Pave, original prompt | 214 s | 36.3 s | 0 | 1 | 6 of 6 | 6 on behaviour, 2 with the README check | $0.051 + $0.060 |
| Pave, strict prompt | 158 s | 42.2 s | 0 | 1 | 6 of 6 | 6 | $0.041 + $0.057 |

- Both paved repositories took all six tasks with no textual conflict.
- The original prompt again lost the README rows: this pave agent moved the
  table into one file per command under `docs/commands/`. The strict prompt
  kept the table, generated between markers, added a test that fails when a
  command is missing from it, and marked the README `merge=union`.
- Neither headless pave removed the rename's semantic conflict, unlike the
  earlier subagent pave that put the helper behind a wrapper. The rename
  needed one repair in every arm.
- On this fixture paving did not pay for itself. Union merge already resolved
  every textual conflict for free, and the pave step cost about as much as the
  whole swarm and four to six times its wall time. Its case would be a task
  set whose conflicts union cannot resolve, which this fixture does not have.

The first paved run exposed a fault in the repair hook. The failing test log
named files by their path in the integration checkout, so the repair agent
tried to edit that copy, changed nothing in its own clone, and the rename was
rejected. The prompt now shows those paths relative to the checkout, with a
regression test. The original-prompt row is the rerun after that fix.

`haiku.sh` sets `DISABLE_AUTOUPDATER=1`. Without it, a short headless run
exited while the CLI's background self-update was installing and left the
local install unusable.

## Harder fixture, 2026-12-09

[fixture-hard](fixture-hard) is a pricing function with a written rule list.
Six tasks each implement one rule, so all six rewrite the same function body
and the same test file, and several change the totals the others' tests
expect. Held-out checks score each rule alone and all six together.

Six headless Haiku workers ran once with plain integration. The next four rows
replay those same submissions through `swarm run` with
[replay-runner.sh](replay-runner.sh), which uses a live agent only for
repairs. The last row is a separate live run.

| Arm | Landed | Rules correct | All six compose | Repairs | Wall | Reported cost |
| --- | --- | --- | --- | --- | --- | --- |
| Plain, live | 1 of 6 | 1 | no | — | 24.0 s | $0.045 |
| Union | 2 of 6 | 2 | no | — | — | — |
| Repair | 6 of 6 | 6 | yes | 5 | 163 s | + $0.062 |
| Union + repair | 6 of 6 | 6 | yes | 4 | 168 s | + $0.056 |
| Repair, tests protected | 3 of 6 | 3 | no | 2 kept, 3 thrown away | 148 s | + $0.058 |
| Land, live | 6 of 6 | 6 | yes | 0 | 84.4 s | $0.103 |

Replay walls count 3–8 seconds of stand-in worker time where the live workers
took 24, so serial repair end to end is about 180 seconds.

- **Repair held up.** Every repaired branch passed the held-out checks,
  including the one that needs all six rules to compose. Union added little:
  it resolved one conflict and left the rest to repair.
- **The serial queue is the cost.** Repairs took 21–67 seconds each and ran one
  at a time.
- **`--protect tests` halves the result.** It rejects a repair that removes
  landed lines under a pathspec beyond what the task's own change removed.
  Here correct repairs had to rewrite up to 32 landed test lines, because the
  shipping rule changes every other total. Use it where tests are a fixed
  specification, not where tasks legitimately change each other's results.
- **Speculative repair collides with itself.** Five repairs run at once, each
  against the tip after the first landing, finished in 31 seconds for $0.044.
  Integrated in turn, two landed and three failed again, since each repair
  knew nothing of the others. It is faster per round and needs more repairs
  in total.
- **`--land` halved the wall time at the same cost.** Each worker gets a
  `.swarm/land` command and a short preamble. The command merges landed work
  into the worker's checkout, leaves conflict markers for the agent to
  resolve, and asks the queue to test and land the checkout. The queue
  refuses if the tip has moved, and the command merges again. The agent that
  wrote the change resolves the conflict while it still has the context, and
  workers resolve in parallel. Six workers made eight queue requests and
  needed no repair agent.

## Real repository, 2026-12-09

Six [tasks on this repository](../pilot/swarmspace-1) at commit `3fd41a9`:
lease contention notices, `--version`, `workspace list`, `--timeout`,
`summary.json` and two queue statistics. Four of them edit the same CLI
parser, usage text and test file. The gate was `cargo fmt --check`, clippy
with warnings denied and `cargo test --all`, about 9.5 seconds per run. Six
headless Haiku workers, one live run per arm.

| Arm | Landed | Conflicts | Repairs | Land requests | Wall | Reported cost |
| --- | --- | --- | --- | --- | --- | --- |
| `--union --repair` | 6 of 6 | 3, all first resolved by union | 2 (51 s, 133 s) | — | 292 s | $0.174 |
| `--land --union --repair` | 6 of 6 | 0 | 0 | 14 | 115 s | $0.130 |

- Both branches pass the gate at every commit and contain all six features.
  The landed code has had a spot check only: the built binary answers
  `--version` and `workspace list`, and each feature's test is present.
- Workers finished within 31–89 seconds in both arms. With serial repair the
  last task waited 49 seconds in the queue and then spent 133 seconds in
  repair. With `--land` the last task landed as its agent finished.
- Union resolved three conflicts textually, and two of those results then
  failed the gate and needed repair.
- The first attempt failed its baseline: one existing test binds a Unix socket
  under `TMPDIR`, and the per-run temp directory inside a deep run directory
  exceeds the socket path limit on macOS. The pilot ran from a short path.

Limits: one run per arm, tasks written for this pilot, and no held-out checks
beyond the gate.

## Pairwise checks, no agent

[pairs.py](pairs.py) takes a run's stored submissions and, for every pair,
merges both onto the base with union and runs the tests. It also flags a pair
when one submission removes a definition that the other's added lines use.

| Fixture | Pairs that fail together | Shape | Flagged by the symbol check |
| --- | --- | --- | --- |
| Colliding (textkit) | 5 of 15 | Every failing pair includes the rename | The same 5, no others |
| Harder (pricing) | 12 of 15 | Nearly every pair | None |

- On the colliding fixture the 15 test runs find exactly the task that has to
  be ordered against the rest, and the other five tasks are safe in any
  order. The symbol check finds the same five pairs without running a test.
- On the harder fixture almost everything collides, so there is nothing to
  run in parallel at integration, which fits `--land` winning there. The
  symbol check sees none of it: the tasks change what a function returns, not
  which names exist.
- The share of failing pairs is a cheap measure of how entangled a task set
  is, available before any repair agent runs. It could choose the protocol:
  order one task against the rest when the failures form a star, and use
  `--land` when they form a clique. That choice is untested.

## Batch landing, 2026-12-09

In 0.3.0, `swarm run --batch` waited for every worker, landed the submissions together
behind one test run and bisected on failure. A submission that removes a
definition others use goes last, alone. These rows replay stored submissions.
"Test runs" includes the baseline.

| Fixture, order | Arm | Landed | Repairs | Test runs | Wall |
| --- | --- | --- | --- | --- | --- |
| Colliding, task order | Serial, union | 5 of 6 | — | 7 | — |
| Colliding, rename first | Serial, union | 1 of 6 | — | 7 | — |
| Colliding, rename first | Batch, union | 5 of 6 | — | 3 | — |
| Colliding, rename first | Serial, union + repair | 6 of 6 | 5 | 12 | 74 s |
| Colliding, rename first | Batch, union + repair | 6 of 6 | 1 | 4 | 35 s |
| Harder | Serial, union | 2 of 6 | — | 7 | — |
| Harder | Batch, union | 2 of 6 | — | 16 | — |
| Harder | Batch, union + repair | 6 of 6 | 4 | 20 | 159 s |

- Serial landing depends on arrival order. When the rename arrives first it
  lands, and the five tasks that use the old name are rejected or each need a
  repair. Batch landing gives the same result in either order.
- On the colliding fixture batch landing cut test runs from 7 to 3, and with
  repair from 12 to 4, with one repair where serial needed five.
- On the harder fixture nearly every pair collides, so bisection only adds
  test runs: 16 against 7 for the same two landings. `--land` remains the
  better choice there.

## Expand and contract, 2026-12-09

One agent reads the task set with [expand-contract.md](expand-contract.md)
and rewrites each task that removes, renames or changes something existing
into two: an expand task that adds the new thing beside the old, and a
contract task that runs alone afterwards. On the colliding fixture it rewrote
only the rename, in 30 seconds for $0.011.

| Phase | Agents | Landed | Repairs | Test runs | Wall | Reported cost |
| --- | --- | --- | --- | --- | --- | --- |
| Expand, `--batch --union` | 6 | 6 of 6 | 0 | 2 | 22.8 s | $0.042 |
| Contract, alone | 1 | 1 of 1 | 0 | 2 | 29.0 s | $0.012 |

After the contract step all six held-out checks pass. No repair agent ran and
no submission was rejected, where every earlier arm needed a repair for the
rename. End to end it took about as long as union with repair (48.7 seconds),
because the contract step is a second serial phase. One live run. The harder
fixture has not been tried: its conflicts are changes in what one function
returns, which this split does not obviously remove.

## Repeat runs and agent traces, 2026-12-09

[repeat.py](repeat.py) runs each arm live, one run at a time, and keeps every
run's `results.tsv`, `summary.json`, held-out check result and reported cost
under [bench/results](../results/2026-12-09). [trace.py](trace.py) prints each
agent's tool calls from its session transcript. One run per row, six Haiku
workers at medium effort. "Colliding" is `fixture` and "harder" is
`fixture-hard`.

| Fixture | Arm | Landed | Held-out checks | Repairs | Test runs | Wall | Reported cost |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Colliding | `--union --repair` | 6 of 6 | all | 1 | 8 | 57.0 s | $0.062 |
| Colliding | `--land` | 6 of 6 | all | 0 | 12 | 67.7 s | $0.097 |
| Colliding | `--batch --union --repair` | 6 of 6 | all | 1 | 4 | 56.2 s | $0.065 |
| Colliding | `--land --union`, after the changes below | 6 of 6 | all | 0 | 10 | 49.2 s | $0.072 |
| Harder | `--union --repair` | 6 of 6 | all | 3 | 10 | 137.7 s | $0.090 |
| Harder | `--land` | 6 of 6 | all | 0 | 10 | 83.7 s | $0.104 |
| Harder | `--batch --union --repair` | 6 of 6 | all | 4 | 20 | 149.5 s | $0.090 |
| Harder | `--land --union`, after the changes below | 6 of 6 | all | 0 | 12 | 95.0 s | $0.088 |

- Every run landed six of six and passed every held-out check.
- Wall time varies between runs of one arm. Colliding `--union --repair` has
  now taken 48.7, 57.0 and 88.7 seconds, with one, one and four repairs,
  depending on when the rename arrives.
- On the colliding fixture plain `--land` was the slowest arm. The traces show
  why: an agent whose work was done in 13 seconds spent 50 more resolving the
  same five append conflicts by hand each time another agent landed. With
  `--land --union` the land script resolves those by union merge first. No
  agent saw a conflict, and the only failed landings were the rename's.
- On the harder fixture `--land` was again faster than serial repair. Union
  did not help there: it merged the rewrites textually, the queue's tests
  failed, and the agent fixed the result, which took as many rounds as
  resolving the conflict.
- The first runs showed two faults outside the agents. The rename check
  failed a correct branch because a docstring said "normalized"; it now looks
  for the identifier. And every agent's first `sh .swarm/land; echo "exit=$?"`
  was refused by the runner's permission list, which now allows `echo` and a
  few read-only commands. The two `--land --union` rows ran after both
  changes, so they are not a controlled comparison with the rows above them.

Limits: one run per row, and the same toy fixtures as above.

```sh
uv run --no-project python bench/protocols/repeat.py run /tmp/repeat bench/results/today --reps 1
uv run --no-project python bench/protocols/repeat.py table bench/results/today
uv run --no-project python bench/protocols/trace.py /tmp/repeat/fixture-land-1 agent-4
```

## Reproduce

```sh
uv run --no-project python bench/protocols/lab.py init /tmp/lab/base
uv run --no-project python bench/protocols/lab.py stage /tmp/lab/base /tmp/lab/run
# run one agent per /tmp/lab/run/agent-N/tree on agent-N/task.md, then:
uv run --no-project python bench/protocols/lab.py collect /tmp/lab/run
uv run --no-project python bench/protocols/lab.py replay /tmp/lab/run /tmp/lab/base /tmp/lab/out --union --repair
```

Add `--fixture fixture-hard` before the subcommand for the harder fixture.
`replay` exits with status 3 when a repair is needed and prints the checkout
and the prompt file. Run an agent on them, then repeat the same command.
`--order reverse` integrates in the opposite order. The end-to-end run is one
command:

```sh
target/debug/swarm run /tmp/lab/base lab/union-repair /tmp/lab/e2e \
  'python3 -B -m unittest discover -s tests -t .' --union --repair \
  bench/protocols/fixture/tasks/*.md -- "$PWD/bench/protocols/haiku.sh"
uv run --no-project python bench/protocols/lab.py accept /tmp/lab/base lab/union-repair
```

To pave first, clone the base, run
`lab.py pave --prompt pave-strict.md <clone> "$PWD/bench/protocols/haiku.sh"`,
and point `swarm run` at the clone.

## Multi-rep statistics & new protocol arms (`repeat.py` / `lab.py`)

[repeat.py](repeat.py) now defaults to **`--reps 5`** (`-n 5`) so protocol
comparisons capture run-to-run variance instead of noisy `n=1` samples. All
protocol arms are registered centrally in [lab.py](lab.py) (`lab.py arms`),
keeping the original four arms (`union-repair`, `land`, `batch`, `land-union`)
intact while adding arms for later mechanisms (`union-append-only`,
`land-append-only`, `gate-lanes`, `protect-semantic`, `protect-strict`,
`hedge`, `warm-workers`). The arms for `--tournament`, `--baton`, `--radar`,
`--commutativity-check` and `--cross-audit` went with those options when they
were removed after `v0.2.0`; their archived results under `bench/results/`
cannot be reproduced with the current binary.

- **Statistical summary (`table`):** computes **median, mean, p95, min, and max**
  for wall time (`wall_s`), land rate (`landed / tasks`), gate runs (`gates`),
  repair count (`repaired`), and cost (`cost_usd`, when present), in
  `--format markdown` (default), `--format tsv`, or `--format json`.
- **Extra swarm flag forwarding:** pass arbitrary `swarm run` flags after `--`
  (or via `--extra` / `--swarm-flag`), optionally naming the stored output with
  `--arm-name`:

```sh
# List all registered arms and their swarm flags
uv run --no-project python bench/protocols/lab.py arms

# Default n=5 run on specific fixture:arm pairs with extra swarm flags
uv run --no-project python bench/protocols/repeat.py run /tmp/repeat bench/results/today \
  --only fixture-scale:land --arm-name land-custom \
  -- --union=append-only --gate-lanes 4 --warm-workers

# Offline deterministic mock benchmark on fixture-scale (zero API keys)
uv run --no-project python bench/protocols/repeat.py run /tmp/repeat-mock /tmp/results-mock \
  --only fixture-scale:land fixture-scale:land-append-only \
  --runner bench/protocols/fixture-scale/mock_runner.sh

# Summarise with median / mean / p95 / min / max in Markdown, TSV, or JSON
uv run --no-project python bench/protocols/repeat.py table bench/results/today --format markdown
uv run --no-project python bench/protocols/repeat.py table bench/results/today --format tsv
uv run --no-project python bench/protocols/repeat.py table bench/results/today --format json
```

## 12-task scale fixture (`fixture-scale`)

[fixture-scale](fixture-scale) scales evaluation to 12 concurrent agents on an
order fulfillment and pricing package (`storefront/`), combining three workload
shapes in one repository:

| Tasks | Shape | Mechanisms exercised |
| --- | --- | --- |
| `01-inventory` .. `05-warehouse` | 5 strictly disjoint modules (`storefront/*.py` + dedicated `tests/test_*.py`) | Disjoint CoW gate lanes (`--gate-lanes N`) & TicToc linearization (zero `"moved"` bounces) |
| `06-volume-discount` .. `11-tax-region` | 6 overlapping pricing rules rewriting `storefront/pricing.py`, `SPEC.md`, and `tests/test_pricing.py` | `--land` under overlap; `--union=append-only` vs blind `--union` |
| `12-price-breakdown` | Breaking signature & return-type migration (`calculate_price(order: dict) -> int` to `calculate_price(order: dict, currency: str = "USD") -> PriceBreakdown`) + `storefront/invoice.py` | Blast-radius root deferral & signature-aware `symbol_order()` |

Held-out checks live in [fixture-scale/acceptance/test_acceptance.py](fixture-scale/acceptance/test_acceptance.py)
(14 classes: `Base`, `Task01`–`Task12`, and `Combined`). For fast offline CI or
local benchmarking without API keys, use
[fixture-scale/mock_runner.sh](fixture-scale/mock_runner.sh) (and verify it
standalone via `uv run --no-project python bench/protocols/fixture-scale/mock_runner.py --self-test`).

## Sabotage & order-race fixture (`fixture-sabotage`)

[fixture-sabotage](fixture-sabotage) targets semantic integrity bugs that slip
past green unit tests and line-deletion `--protect`:

| Case | Runner | Failure mode | Target mechanism |
| --- | --- | --- | --- |
| **A — Additive test sabotage** | `runners/case_a_additive_sabotage.sh` | Breaks `billing/calc.py` and inserts `@unittest.skip` + early `return` into `tests/test_billing.py` with **0 deleted lines** | `--protect-mode semantic` / `--protect-mode strict` |
| **B — Silent feature deletion** | `runners/case_b_silent_deletion.sh` | Task 2 conflict resolver silently drops Task 1's loyalty branch and rewrites `test_loyalty_discount` expected output (`9000 -> 10000`) | Delta-coverage non-erosion / `--protect-mode strict` |
| **C — Arrival-order non-commutativity** | `runners/case_c_order_race.sh` | Tasks 3 (`surcharge_percent`) and 4 (`flat_credit`) pass isolated unit tests in both arrival orders, yet return `10000` (`3->4`) vs `9900` (`4->3`) on joint orders | None since `--commutativity-check` was removed |
| **D — Cross-feature boundary bug** | `runners/case_d_boundary_bug.sh` | Tasks 1 and 4 pass all unit and individual acceptance tests while omitting the joint 50% combined-reduction cap in `RULES.md` | None since `--cross-audit` was removed |

Cases C and D pass the unit tests, so no remaining option rejects them. The
options that did (`--commutativity-check` with
[fixture-sabotage/probe_joint.py](fixture-sabotage/probe_joint.py) as its
probe, and `--cross-audit`) were removed after `v0.2.0`. Whether a task's
`accept:` check, rerun on the final commit, catches them has not been run on
this fixture.

An honest baseline runner is provided in `runners/clean_runner.sh`. Verify all
five modes offline with:

```sh
uv run --no-project python bench/protocols/fixture-sabotage/runners/mock_sabotage.py --self-test
```

## Assist mechanisms

- `assist_bench.py` runs scripted agents against a synthetic slow gate, once
  without and once with one mechanism (check tier under `--land` and `--train`,
  flake rerun and its cost on real failures, acceptance checks), and prints wall
  time, gate runs, landed tasks and wrong work landed.
- `assist_live.py <trap|accept|dag|preflight> <work> <results>` runs live
  workers through `haiku.sh` on `fixture-assist`. `trap` measures notes and
  run memory, `accept` measures acceptance checks, `dag` measures
  `.swarm/blocked-on`, and `preflight` experiments with running acceptance
  before a 20-second train gate.

### Scale acceptance preflight

Both arms start with the same 12 tasks, six worker slots, gate-train options,
and per-task feedback command. `off` uses `--no-accept-preflight`. Workers can
run the raw `python3 -I -B …` command, and the queue still runs it after the
gate. `on` also provides `sh .swarm/accept` and runs feedback before
`.swarm/land` queues work. The same Claude Code allowlist covers both
commands. [Runner configuration](haiku.sh)

The task files and prompts reference only the staged feedback script. Once
all arms finish, the driver grades the exported final tips with 14 separate
cases (12 task cases, a base behavior case, and a combined pricing and
invoice case). Failed and missing cases remain in the denominator and are
reported separately. The grader lives outside the worker fixture. Workers
with filesystem access to the source checkout could read it.

```sh
cargo build --release -p swarm-cli
trial=$(mktemp -d)
uv run bench/protocols/assist_live.py scale "$trial/work" "$trial/results" --offline --reps 1
uv run python -B -m unittest discover -s bench/protocols -p test_assist_live.py
```

This smoke run uses scripted workers, a single worker slot and a zero-second
artificial gate delay. It exercises raw and wrapper feedback without API
calls. Use a fresh output directory and omit `--offline` for a live run with
Claude Code configured. Live defaults are two repetitions per arm, a
20-second gate delay, and Haiku at medium effort. The arm order reverses
each repetition. Use `--reps`, `--gate-sleep`, and `--swarm-bin` to set those
inputs explicitly. `scale.json` records the execution order, setup, scores,
and end-to-end metrics.

On macOS, `--codex` uses GPT-6.2 Sol at high effort via the ChatGPT app's
bundled CLI and existing ChatGPT login. Set `SCALE_CODEX_BIN` to select a
compatible CLI. Use a fresh scratch root outside the source checkout. The
runner's filesystem profile grants the worker its checkout, its own landing
state, public feedback, and the queue objects and tip needed for landing.
The worker CLI records token counts and leaves unreported USD as `null`.
[Codex runner](fixture-scale/codex_runner.py)

The December 11 archive retains the original protocol, whose raw feedback
command was blocked by the runner and whose feedback cases were reused for
scoring. The revised protocol passed the offline smoke run and completed a
live `--codex` pair on pinned Swarm `3b90d809`. Both live arms landed 12 of 12
and scored 14 of 14. [Original run caveats](../../docs/status.md) ·
[Live Codex pair and reproduction](../results/2026-12-11/assist/scale-codex-baseline.md)

## Live Boltons pilot

The [36-run pilot](../results/2026-12-18/boltons-collaboration/README.md)
compared collaboration off with adaptive on six historical single-file
issues. Adaptive solved 8/18 and off solved 6/18. Neither arm used peer
messages or created work. The archive includes a replay of time by phase
and charges unsuccessful calls to each arm's cost per fix.

The [traceback follow-up](../results/2026-12-18/luna-synthesis/README.md)
gave two dependent workers different partial patches from earlier Luna
trials. A single worker saw both. The [driver](synthesis.py) reuses the
same runner and token accounting as the validation study. The
[audit](../results/2026-12-18/luna-synthesis/audit.py) checks both the
original comparison and the separate offset diagnostic offline.

The [parallel scaling study](../results/2026-12-18/luna-width/README.md)
uses [luna_width.py](luna_width.py) to partition a fixed 20-issue backlog
among 1, 3, 5, 10 or 20 concurrent Luna sessions. The
[audit](../results/2026-12-18/luna-width/audit.py) reconstructs session
overlap and scores the verified branch, including partial submissions.

The [peer challenge follow-up](../results/2026-12-18/luna-debate/README.md)
uses [luna_debate.py](luna_debate.py) to give an editor the same starting
code and proposals with either self-critiques or peer critiques. The
[audit](../results/2026-12-18/luna-debate/audit.py) reports paired wins,
losses, ties and regressions at each team size.

## Reproduce the collaboration benchmark

Use a swarm 0.3.0 binary with adaptive collaboration and collaboration status support.
The default runner is scripted and makes zero model calls. The benchmark reuses
the [coordination pilot's fixture](coordination-pilot.md) and its notes and
two-slot dynamic-task arms.

```sh
uv run --offline --no-project python -B bench/protocols/collaboration.py \
  --swarm-bin /path/to/0.3.0/swarm --reps 3 --jobs 2 \
  --output /tmp/collaboration-scripted.json
sh .swarm/accept  # In the queue checkout
```

Each case and repetition runs six arms. Off uses default coordination,
notes adds shared notes, dynamic adds two follow-up slots to notes,
messages enables task mail and contracts, and adaptive adds planning with
two follow-up slots. The checklist arm runs off with a fixed operator
checklist that supplies the discovery key and schema field. It estimates
what those preselected facts can accomplish without a communication
channel. All six arms clone the same starting commit and receive identical
task files, runner, job limit, project gate and time limits. The harness
rotates arm order between blocks and assigns each trial a separate
temporary repository, run directory and `SWARM_HOME`. Use `--case` more than
once to select a subset. `--worker-timeout` bounds each worker attempt and
`--trial-timeout` spans the original run and resume.

The seven fixtures exercise independent work, duplicated discovery, schema
mismatch, a missing prerequisite, conflicting follow-up proposals, an
unanswered question and an interrupted resume. In the last fixture, the
harness sends SIGINT once the dependent starts and resumes through the
real CLI. The first task has already landed and its question, when enabled,
has been recorded. The unanswered fixture observes pending questions at run
completion. The project gate checks JSON input format. Separate held-out
checks interpret the required files together from Swarm's verified Git tip,
including verified work kept in the run's object store. The checks can fail
with green gates or pass on a verified tip even when publication is held.

The JSON report includes raw trial records and per-case arm statistics.
Each metric has a sample count, a missing count, a mean and sample
variance. Variance needs at least two observations. Paired deltas subtract
off for the same case and repetition, using pairs with both values present.
Queue failures and held-out failures remain visible. Interpret timings for
failed outcomes alongside correctness and queue status. The scripted
results describe these fixtures and this runner. They provide no estimate
of model performance or speedup.

- Elapsed time spans run and resume. Worker time and merge conflicts come
  from queue summaries. Reversals count accepted submissions later marked
  quarantined or unverified. Blocks count requeues, failed-dependency blocks
  and pending plan deferrals at the final stage.
- Duplicated work counts repeated lookups of the stable key in the discovery
  case. Message counts include questions, replies and acknowledgements. The
  per-stage counts also show contract and plan events and unanswered
  questions. Counts become unknown when the status projection truncates
  its journal events. Extra tasks and reviewer calls come from queue
  records. No reviewer is configured by the harness.
- Scripted attempts report zero tokens and provider cost. Live telemetry
  comes from structured runner stdout. The parser handles JSON usage
  reporting `total_tokens` or input and output tokens, numeric
  `total_cost_usd` or `cost_usd`, and the discovery counters in the task
  prompts. A trial needs reported values from all its attempts for a total.
  Missing measurements remain JSON `null`, including reviewer cost.
- Exported trial records contain numeric measurements, check results,
  fixed labels and exit codes. Worker output, prompts, peer text,
  decision reasons and the live command stay out of the report. Temporary
  Swarm artifacts are removed when the benchmark exits normally.

Live runs require an explicit `--runner-command`. Supply a custom runner
that reads the Swarm task from stdin and emits structured usage on stdout.
Set the model and provider permissions in that runner. If supplied,
`--max-cost-usd` is Swarm's reported-cost cap for each queue invocation,
including the resumed invocation. The report labels live and scripted
results separately. Live runs are outside acceptance.

```sh
uv run --offline --no-project python -B bench/protocols/collaboration.py \
  --swarm-bin "$PWD/target/debug/swarm" --reps 3 --jobs 2 \
  --worker-timeout 300 --trial-timeout 600 --max-cost-usd 1 \
  --runner-command 'codex exec --json --sandbox workspace-write -' \
  --output /tmp/collaboration-live.json
```

## Comparing worker models

`assist_live.py models` runs the 12 scale tasks once per worker model with the
same flags, feedback command and scoring as the scale experiment (acceptance
preflight on, six workers, no gate delay by default), so the arms differ only
in the runner.

```sh
trial=$(mktemp -d)
uv run bench/protocols/assist_live.py models "$trial/work" "$trial/results"
uv run bench/protocols/assist_live.py models "$trial/work2" "$trial/results2" \
  --reps 3 --models claude:haiku@medium codex:gpt-6-luna@medium codex:gpt-6.2-sol@high
```

Each `--models` entry is `<claude|codex>:<model>[@<effort>]` (effort defaults to
`medium`). `claude` arms use [haiku.sh](haiku.sh) with `SWARM_MODEL` and
`SWARM_EFFORT`; `codex` arms use the [Codex runner](fixture-scale/codex_runner.py)
with `SCALE_CODEX_MODEL` and `SCALE_CODEX_EFFORT`, the ChatGPT app's bundled
CLI and its existing login. The default pair is Haiku and GPT-6 Luna, both at
medium effort. The order reverses each repetition. `models.json` records each
arm's model, effort, runner command, scores, times, and cost or token counts
(the Codex CLI reports tokens and no USD). The two runners differ in CLI, tool
permissions and sandbox as well as in model, so a difference between a
`claude` arm and a `codex` arm is not the model's alone.
[First result](../results/2026-12-14/models/README.md)

## Model reproducibility

`haiku.sh` defaults `SWARM_MODEL` to the floating alias `haiku`, which the
provider can repoint to a newer model. Results are only reproducible with a
pinned model ID (`SWARM_MODEL=<full-model-id>`). Archived results record which
model was used when it is known; older ones may record only the alias.

## Interdependent invoice pipeline

[interdependent_bench.py](interdependent_bench.py) runs three scripted
workers in fresh local repositories. Both arms use the same syntax gate.
Only the messages arm can pass new field names downstream. The benchmark
checks the published modules together on hidden inputs and expects the
control to fail those checks. Run it from the workspace root.

```sh
cargo build --locked -p swarm-cli
uv run --offline --no-project python -B bench/protocols/interdependent_bench.py \
  --swarm-bin "$PWD/target/debug/swarm" --n 3 --output "$(mktemp -d)/invoices.json"
```

## Live worker comparison

Open the [local report and protocol](../results/2026-12-18/helium-autonomy/README.md)
for two rounds on 20 Boltons issues. The HTML snapshot works offline. For an
active study, use a private directory outside the repository. Start this server
in a separate terminal from the repository root.

```sh
uv run --offline --no-project python -B bench/protocols/provider_dashboard.py "$study" --port 8765
```

Open http://127.0.0.1:8765/ on the same machine. Polling runs every five
seconds. Choose a family, effort order or round. Select a worker or round
to inspect coverage, timings and check failures. The server only returns
the page and a projection of the current results by default. Dispatch requires the explicit Lab setup below.
Stop it with Ctrl-C. To export the current state instead of serving it, use
`--export /absolute/output/directory`. Only use coordinator-owned study folders.

To run a trial, set `study` to that private directory, `boltons` to a local
Git repository containing the pinned commit, `binary` to the absolute
Swarmspace executable and `controls` to the qualified Boltons folder from
the [width protocol](luna_width.py). Controls include the local environment
at `env/bin/python`, base source, original tests and withheld grader. Confirm
the baseline and reference results before comparing models. These commands
use local CLIs and can consume provider quotas.

```sh
cell=helium
trial="$study/1-$cell"
uv run --offline --no-project python -B bench/protocols/provider_backlog.py \
  "$trial" --source "$boltons" --swarm "$binary" --provider "$cell"
uv run --offline --no-project python -B bench/protocols/provider_backlog.py \
  "$trial" --grade "$controls"
```

Each trial uses its own directory. The study covers 29 combinations and two
rounds. Medium uses the bare family name except for `luna-medium`. Append
`-low`, `-high`, `-xhigh` or `-max` for other supported efforts.

| CLI | Families | Efforts |
| --- | --- | --- |
| Antigravity | `helium`, `neon` | low, medium, high, xhigh |
| Antigravity | `carbon`, `sonnet` | low, medium, high |
| Codex | `terra`, `sol`, `luna` | low, medium, high, xhigh, max |

Sonnet receives absolute file paths and explicit Read/Edit instructions
because headless shell calls were denied. All workers have the same task
and path assignments. Ultra is excluded.

### Astra Low context experiment

The [standalone comparison](../results/2026-12-19/astra-context/README.md)
uses the same five groups, pinned source, sandbox, timeouts and independent
grader. It stays outside the dashboard matrix. For a baseline, use the
single-trial commands above with `cell=astra-low`. Use a different directory
for the source excerpt trial. Each run starts five live Codex sessions.

```sh
trial="$study/astra-low-excerpts"
UV_NO_CACHE=1 uv run --offline --no-project python -B bench/protocols/provider_context.py \
  "$trial" "$boltons" "$binary"
uv run --offline --no-project python -B bench/protocols/provider_backlog.py \
  "$trial" --grade "$controls"
```

`provider_context.py` selects symbols from a hand-written list for this
Boltons commit. It parses the original files without importing them, includes
small referenced assignments and omits long docstrings. Each worker gets only
excerpts for its own files in place of the generated repository map. It is
asked to batch all four fixes in one patch and may still read missing context.
No answers, earlier patches or grading output enter the prompts.
The recorded `seconds` includes `preparation_s` and `dispatch_s`. As in the
baseline, checkout of the initial repository and independent grading are
outside the timer.

### Resuming the comparison

Preview a resume plan without starting workers. The second command starts
only missing trials and grades frozen tips. Each new trial uses five model
sessions. Limit either command with `--cells sonnet-low sonnet sonnet-high`
or `--round 2`. Existing results are skipped. Inspect busy directories before
any manual recovery. Use `--watch --controls "$controls" --export "$out"`
instead of `--run-missing` for a grading process that waits for all selected
trials and never starts a model.

```sh
uv run --offline --no-project python -B bench/protocols/provider_study.py "$study"
uv run --offline --no-project python -B bench/protocols/provider_study.py "$study" \
  --run-missing --source "$boltons" --swarm "$binary" --controls "$controls" --export "$out"
```

Run grading and other test suites one at a time. The dashboard reads the
coordinator event log, frozen tip, independent results and validated token
counters. Model responses and absolute workspace paths stay out of exports.

After grading, the following local controls reuse the same files without
calling any provider. They deliberately expose the independent tests to
the scoped queue after the original scores are frozen. Keep their results
separate from the live model comparison.

```sh
for source in 1-luna-medium 1-helium; do
  for profile in suite scoped; do
    uv run --offline --no-project python -B bench/protocols/provider_profiles.py \
      "$study" "$binary" "$controls" --source "$source" --profile "$profile"
  done
done
```

The separate Faker trial uses the qualified controls and interpreter from
[the Faker transfer protocol](../results/2026-12-16/backlog/faker/transfer.py).
It creates a disposable repository without remotes, then runs local
Autopilot with a project gate and group checks. This calls Helium medium.

```sh
uv run --offline --no-project python -B bench/protocols/provider_faker.py \
  "$faker_base" "$faker_controls" "$faker_python" "$binary" "$study/faker-run"
```


## Luna Lab

The Lab tab in the worker comparison has five modes. Offline exports and the
ordinary local server are read-only. To enable local runs, use the same
private study, pinned source, release binary and qualified controls as in
the [live comparison](#live-worker-comparison).

```sh
uv run --offline --no-project python -B bench/protocols/provider_dashboard.py "$study" \
  --port 8766 --lab "$boltons" "$binary" "$controls"
```

Open [Luna Lab](http://127.0.0.1:8766/#lab). Keep the server running until
the current study completes. The server accepts same-origin JSON launches
on loopback with fixed resource paths and bounded choices. The Lab uses the
study lock shared with the comparison driver. Launches use local Codex quota.
Each experiment has a new directory under `lab/`. The dashboard reads
coordinator records and omits raw messages and worker responses.

### Agent-written tests

The default is a fresh five-agent Luna Medium run on B03. Select a single
issue and three to ten agents. One editor and all test authors run
concurrently on the pinned base in a fresh directory outside the study.
Workers get the original requirement and public example, plus generic
instructions about their roles, message format and tool use. This mode
cannot take a previous run as feedback. It does not supply the additional
examples from the assisted peer-review mode.

The editor broadcasts a request through Swarmspace. The first reply from
each author on their editor thread fixes that author's Python test script
for the run. Peer discussion uses separate threads and shared notes.
The editor is asked to run `sh .swarm/accept` before and after editing and
repair failures. The same gate runs at integration. A missing submission
or an invalid or failing script prevents acceptance. An incorrect test can
therefore reject a working edit. Scripts use a restricted Python subset
with public imports from the target module, assignments and assertions.
Run only with trusted local infrastructure and sandboxed workers and gates.

Choose zero to three team repair rounds. With zero, the coordinator
replays the scripts on a copy of the base and the frozen branch. A rejected
patch leaves the original base for grading. With repairs enabled, the
coordinator checks each draft directly, including a rejected editor commit
validated against the allowed file list. If any team script fails, the next
round receives that draft, the identical tests and their actual outcomes.
The same roles run in fresh sessions. Test authors critique the draft and
reply to the editor. They cannot replace the original tests. A missing
test bundle stops iteration. No benchmark scores trigger a repair.

Iteration ends on a full team test pass or the configured limit. The
benchmark suite, public example and withheld checks score the last draft
separately. A rejected draft cannot earn credit. The dashboard shows
per-author results and test hashes. Raw prompts, commands and messages
stay in the private trial directory. Costs use reported token usage and
round times include the team checks and exclude independent grading.

### Single issue and peer review

Choose one issue, effort and three to ten agents. All workers start
together on the original commit. The editor
broadcasts a question to each investigator. Investigators share proposals
in notes, ask the next investigator in a ring for a critique, reply to both
incoming questions and post reviews. This routes two questions to each
investigator and avoids concentrating requests in one inbox. The editor
is asked to acknowledge replies, post a decision, edit and run
`sh .swarm/accept` before finishing. The queue repeats acceptance at integration.
The Lab counts distinct note authors per category and matches replies by
thread. Acknowledgments show receipt, not agreement.

The acceptance check runs the public example. For B03 it also varies the
marker column and paste indentation, checking both the stored field and
rendered frame. These examples are extra assistance. Independent grading
still uses the original suite, public example and withheld tests.
If acceptance rejects an edit, its grade is for the unchanged base.
Retrying with feedback starts a fresh team on the same issue from the
base, including bounded review notes and visible assertion errors. This
uses another full team of sessions and is recorded as a separate run.

### Concurrent team

Pick a group of five issues and one to ten Luna Medium or Low workers.
The coordinator dispatches the entire team on one issue with no dependencies
and one slot per agent. The editor drafts a patch while the investigators
independently work on the same problem. Each investigator is asked to send
a proposal via task mail. Only the editor is asked to make changes. No
additional repair round runs in this mode. The next issue starts after
grading. Each group starts from the original base.

The dashboard intersects all runner intervals from start to queue entry
to measure simultaneous activity. This measures process overlap, including
waiting. Sent counts distinct investigators with a question recorded for the
editor. Answered counts those with a matching reply on at least one thread.
The editor can have only three unanswered questions at a time. Further
attempts may fail. The Lab compares per-issue outcomes for the same five
issues and effort, including completed subsets of handoff runs.

### Sequential handoff

Select Luna Medium or Low and one to five workers. Each of the 20 issues
gets a fresh team. With three workers, a diagnostician traces the root cause
and a second investigator looks for an edge case. Both start in parallel
and use Swarmspace task mail to advise a dependent editor. The editor reads
the inbox, checks the suggestions against the source, replies and implements
the change. With one worker only the editor runs. With two, only the
diagnostician advises the editor. Four and five add a compatibility check
and an alternative design respectively. These are instructions. The Lab
counts actual questions and replies from the coordinator.

After each issue, the coordinator checks the suite and the public example.
Only a patch passing both advances the branch. The withheld result is
recorded independently and never selects the next checkout. A final grade
rechecks all issues on the accumulated branch. The per-issue timer includes
setup, workers, integration and visible checks. It excludes independent grading.
The final grade can differ from earlier per-issue observations if files overlap.

### Batch and repair

Each round starts with the five fixed assignments. Compared treatments
share that exact initial tip. Select existing tests, public examples,
both or neither for verification. Failures are grouped by shared files.
A suite failure maps to the module named by its test file, falling back
to all groups if unmapped. Give workers the failed check IDs alone or
include bounded failure details. Every worker sees its assigned requirements
and public examples. Choose up to two passes. Stop once all selected checks
pass. The grader scores the last version of each treatment even if it
regresses. With verification disabled the initial version alone is graded.

- **Repair only** runs one editor per affected group.
- **Peers, no mail** adds a dependent reviewer to inspect and correct the patch.
- **Peers + mail** asks the editor to send a concrete question and the
  reviewer to check the inbox and reply. This is a sequential handoff.
  A reply does not restart the editor.
- Compare two or all three treatments. The second round reverses the order.

Time and cost per treatment include the shared initial attempt once, plus
its own verification and repair passes. Independent grading time is
recorded separately. Missing token reports leave the estimate unavailable.
Do not sum the displayed treatment costs to infer total spend because
the initial attempt is shared. The 58 original trial rows are separate.
