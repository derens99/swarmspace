# Historical reproducer trial

This prototype trial uses real upstream fix commits and their immediate
parents. The [case manifest](cases.json) contains 21 distinct cases from
more-itertools, TinyDB, python-dotenv and humantime. Requests are manually
paraphrased from upstream fix descriptions. They are more precise than many
ordinary issue reports. This is a historical regression sample, with no
claim of random selection or resistance to model training contamination.
These projects were outside the existing campaign workloads.

Build the coordinator and hardened checkout bridge with

```sh
cargo build --locked -p swarm-cli -p swarm-queue --bin swarm --example campaign_checkout
```

Create a private directory. The driver fetches missing upstream histories
into bare repositories using `campaign_checkout git`. Do not place solution
manifests or fixes in model context. Then run

```sh
uv run --offline --no-project python -B bench/reproduce/run.py /absolute/private/lab
```

This command spends model credits using the existing authenticated Codex
CLI and its default model. It runs sequentially with one investigation and
at most one independent review per issue. It resumes saved result rows,
never regenerating a completed failure. Runtime diagnostics and original
responses are retained in the private lab. Rates and billed spend are not
estimated. It uses a temporary `SWARM_HOME` under the lab.

The model receives only the request and excerpts from the buggy commit.
It receives no fix hash, patch, future history or withheld reference result.
The model tools are disabled. Checkouts use coordinator-owned Git state.
Only accepted, repeatably failing tests with passing controls are replayed
on the pinned fix, unchanged and without a model call. A reference result
of `passed` counts as a correct reproducer. All other statuses, including
errors, remain in the denominator. A failed reference test is evidence
against the generated expectation or example, even if triage approved it.

This initial sample tests positive historical cases. It does not measure
ambiguous-request detection, false discovery rate, developer time saved,
repair quality or general support for dependencies and build systems.

After the positive sample completes, run the small follow-up control sample
with `uv run --offline --no-project python -B bench/reproduce/controls.py /absolute/private/lab`.
It reuses two fixed revisions and adds one ambiguous request. These three
checks are reported separately and cannot estimate a general false discovery
rate. Summarize positive-case coverage with
`uv run --offline --no-project python -B bench/reproduce/report.py /absolute/private/lab/results.json`.
