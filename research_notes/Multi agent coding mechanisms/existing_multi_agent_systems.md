# Existing Multi-Agent LLM Coding Systems: Mechanisms, Results, and Failure Modes

Scope: systems where several LLM coding agents work on one codebase, 2023 to late 2026, weighted to 2025-2026. Verification status is marked per claim. "Author-reported" means the number or claim comes from the publishing organisation and has not been independently checked. "Secondary" means taken from a summary, not the primary source. Searches were run on 2026-12-09.

Source-quality caveat: the Cursor posts are company self-reports with no raw data. The CAID paper is a single academic preprint, and its abstract headline deltas do not reconcile with its own table (see Q2). The MAST numbers are from one peer-reviewed-style study with a fixed set of frameworks.

---

## Q1. Which coordination mechanisms have been tried, and which worked?

### Takeaway
Across the sources found, the mechanisms tried are: (a) a shared workspace with a lock file, (b) a shared workspace with optimistic concurrency, (c) isolated git worktrees with a central manager that merges, (d) a planner/worker/judge hierarchy with workers that never talk to each other, and (e) a single-threaded agent with no parallelism. The only system with published numbers for a shared lock-based design reports it collapsed under contention. Isolation (worktrees) beat shared workspace in the one controlled ablation found. No source reports a working merge queue or agent-driven conflict resolution at scale.

### Cited Findings
- Cursor's first multi-agent design was equal-status agents coordinating through a shared file with locks. "Twenty agents would slow to the throughput of 1-3 with most time spent waiting on locks." Agents held locks too long, forgot to release them, and sometimes updated the file without locking. — [Cursor, "Scaling long-running autonomous coding" (Wilson Lin, 2026-01-14)](https://cursor.com/blog/scaling-agents) (author-reported; a second Cursor-page fetch quoted the same figure, see Q2 sources)
- Cursor tried optimistic concurrency control (reads free, writes fail if state changed since last read). It "reduced overhead but didn't eliminate confusion." — [Cursor, "Scaling long-running autonomous coding"](https://cursor.com/blog/scaling-agents) (author-reported)
- Cursor's final design: planners explore the codebase and create tasks, and can spawn sub-planners. Workers "focus entirely on completing" assigned tasks, do not coordinate with other workers or planners, push changes to the same branch, and return one handoff to the requesting planner. A judge agent decides at the end of each cycle whether to continue, and the next iteration "start[s] fresh." — [Cursor, "Scaling long-running autonomous coding"](https://cursor.com/blog/scaling-agents); [Cursor, "Self-driving codebases" post](https://cursor.com/blog/self-driving-codebases) (author-reported)
- Cursor built an integrator role (pushing, rebasing, conflict resolution, merging) and then removed it because "There were hundreds of workers and one gate." Removing it made workers resolve conflicts themselves. — [Cursor, "Self-driving codebases" post](https://cursor.com/blog/self-driving-codebases); [Cursor, "Scaling long-running autonomous coding"](https://cursor.com/blog/scaling-agents) (author-reported)
- Cursor removed an independent judge from an earlier continuous-executor design "to simplify the system" and noted agents were "reasonably good at following instructions to completion." — [Cursor, "Self-driving codebases" post](https://cursor.com/blog/self-driving-codebases) (author-reported)
- CAID (Geng and Neubig, CMU): a central manager builds dependency-aware task plans, runs subtasks concurrently, each engineer agent in its own git worktree, and the manager merges completed work and reassigns tasks. Ablation on PaperBench: single agent 57.2%, shared workspace ("soft isolation") 55.5%, worktree isolation 63.3%. On Commit0-Lite: single 53.1%, shared 56.1%, worktrees 59.1%. — [arXiv:2603.21489, Table 3, Sec. 4.1](https://arxiv.org/html/2603.21489v1) (paper; numbers extracted from HTML, not independently verified)
- Multi-agent research (non-coding) by Anthropic: a lead Claude Opus 4 with Sonnet 4 subagents beat single-agent Opus 4 by 90.2% on an internal research eval. Parallel subagent calls cut research time by up to 90% on complex queries. — [Anthropic, "How we built our multi-agent research system"](https://www.anthropic.com/engineering/multi-agent-research-system) (author-reported; the post date is unverified, secondary sources disagree between Sept 2024 and June 2025)
- MAST paper ChatDev case: a workflow change ensuring the CEO agent has the final say raised task success by +9.4%. A high-level task-objective verification step on ProgramDev raised success by +15.6%. — [Cemri et al., "Why Do Multi-Agent LLM Systems Fail?", arXiv:2503.13657](https://arxiv.org/html/2503.13657v3) (paper; the ChatDev number is the paper's reported figure)
- OpenAI Codex (cloud, launched May 2025): each task runs in its own sandbox preloaded with the repo. Its guidance is to give parallel agents non-overlapping scopes. — [OpenAI, "Introducing Codex"](https://openai.com/index/introducing-codex/) (author-reported, launch post; the "non-overlapping scope" line is from a secondary training piece, unverified against the primary post)
- Codex app worktrees: created under `$CODEX_HOME/worktrees` in detached HEAD state; by default keeps the most recent 15 Codex-managed worktrees. — [OpenAI Codex docs, Worktrees](https://developers.openai.com/codex/app/worktrees) (official docs)

### Inferences
- Lock-based shared state did not survive contact with hundreds of agents. The problem is lock hold time and failure to release, not lock granularity alone (Cursor's own diagnosis of brittleness).
- Worktree isolation outperforms shared-workspace in the one ablation found, but both are compared only against a single agent on two benchmarks.
- Cursor's removal of the integrator is a negative result on a central merge gate: it did not scale. Whether a distributed merge process (workers resolving their own conflicts) is safe is not shown by any source beyond Cursor's own report.

### Gaps
- Not verified: Devin / Cognition multi-agent setups, Google Jules, GitHub Copilot coding agent, Factory, Replit. I did not research these.
- No source found with measured results for a true merge queue (e.g. batching or bisecting agent PRs), or for a blackboard architecture on coding tasks.
- MetaGPT and ChatDev 2023 benchmark numbers were not pulled directly; only the MAST-paper ChatDev number is cited.

---

## Q2. What did Cursor report about scaling to hundreds of agents?

### Takeaway
Cursor reports running several hundred concurrent agents on one repo for about a week, producing roughly 1,000 commits per hour across 10M tool calls at peak. Its bottlenecks, in its own account, were lock contention on a shared file (20 agents reduced to 1-3 effective throughput), a central integrator that became a single gate, and a per-commit "100% correct" requirement that serialised the system. Disk I/O from concurrent compilations was reported at "many GB/s." Its final design removed the integrator, made workers independent, and tolerated transient conflicts.

### Cited Findings
- Scale: "hundreds of concurrent agents," peak around "several hundred," one-week run, "~1,000 commits per hour across 10M tool calls." — [Cursor, "Self-driving codebases"](https://cursor.com/blog/self-driving-codebases) (author-reported)
- Browser built from scratch: "close to a week," over 1M lines across about 1,000 files. Solid-to-React migration: +266K/-193K over three weeks, "passing CI and early checks, but still needs careful review." Video rendering 25x faster via a Rust rewrite. — [Cursor, "Scaling long-running autonomous coding"](https://cursor.com/blog/scaling-agents) (author-reported; a third-party commentator called the browser output buggy, unverified)
- Ongoing projects named: Java LSP 7.4K commits / 550K LoC; Windows 7 emulator 14.6K commits / 1.2M LoC; Excel 12K commits / 1.6M LoC. — [Cursor, "Scaling long-running autonomous coding"](https://cursor.com/blog/scaling-agents) (author-reported; no independent verification)
- Lock bottleneck: "Twenty agents would slow to the throughput of 1-3 with most time spent waiting on locks." — [Cursor, "Self-driving codebases"](https://cursor.com/blog/self-driving-codebases) (author-reported)
- Integrator bottleneck: removed because "There were hundreds of workers and one gate." — [Cursor, "Self-driving codebases"](https://cursor.com/blog/self-driving-codebases) (author-reported)
- Per-commit correctness: requiring 100% correctness before each commit "caused major serialization and slowdowns"; a single small error could stall the system. Cursor accepted a small steady error rate and suggested a periodic snapshot plus fixup pass to a "green" branch, framed as a possibility, not a shipped result. — [Cursor, "Self-driving codebases"](https://cursor.com/blog/self-driving-codebases) (author-reported)
- Disk I/O: hundreds of concurrent compilations reached "many GB/s" of disk I/O. Cited as a bottleneck in the post; no further detail. — [Cursor, "Self-driving codebases"](https://cursor.com/blog/self-driving-codebases) (author-reported)
- Failure modes beyond locks: agents could fail while holding locks, reacquire locks they already held; in the flat design agents "avoided hard tasks and made small, safe changes" (churn without progress); long runs needed periodic fresh starts; planners should wake on task completion but did not. — [Cursor, "Scaling long-running autonomous coding"](https://cursor.com/blog/scaling-agents) (author-reported)
- Model per role: GPT-5.2 judged better than GPT-5.1-Codex as planner; Opus 4.5 "tends to stop earlier and take shortcuts." Cursor now assigns models per role. — [Cursor, "Scaling long-running autonomous coding"](https://cursor.com/blog/scaling-agents) (author-reported)
- Conclusions: "The best system is often simpler than you'd expect"; structure should sit "in the middle" (too little causes conflict and duplicated work; too much causes fragility); "the prompts matter more"; "nowhere near optimal." — [Cursor, "Scaling long-running autonomous coding"](https://cursor.com/blog/scaling-agents) (author-reported)
- Secondary: Michael Truell's "third era" essay (Feb 26, 2026) says 35% of Cursor's internally merged PRs were created by autonomous cloud agents at publication. — [Cursor, "The third era"](https://cursor.com/blog/third-era) (secondary summary; figure not verified against the post itself)

### Inferences
- Cursor's bottlenecks cluster around a central serial point (lock, integrator, all-green gate). Its fix was to remove central serial points, not to speed them up.
- Disk I/O was mentioned but not analysed. Whether it was the binding constraint is not stated.

### Gaps
- Cursor does not report merge-conflict rates, PR counts per agent, or cost. Cursor's "self-driving codebases" post reports no PR counts and no independent measurement.
- No independent replication of the browser, Solid-to-React, or LSP claims was found.
- The "scaling agents" page's own text on the final judge/worker interaction was fetched through a summarising model; the exact wording should be checked against the primary post before quoting.

---

## Q3. What does the CAID paper (arXiv 2603.21489) report on isolated worktrees vs shared workspaces, and on gains past ~4 agents?

### Takeaway
CAID (Geng and Neubig, CMU, submitted 23 March 2026) reports that worktree isolation with a central manager beats a shared workspace and a single agent on PaperBench and Commit0-Lite. But its engineer-count result is non-monotonic: gains flatten or reverse as engineers are added. The paper does not state a clean "past ~4 agents" threshold; the decline it reports is at 8 engineers on Commit0-Lite. Its abstract headline deltas do not match the table, so use the table numbers.

### Cited Findings
- Setup: benchmarks Commit0-Lite and PaperBench; models GLM 4.7, MiniMax 2.5, Claude Sonnet 4.5; OpenHands agent SDK v1.11.0. Single agent max_iterations=100; in multi-agent runs the manager gets 50 and each engineer 80. — [arXiv:2603.21489, Sec. 3.2-3.4](https://arxiv.org/html/2603.21489v1) (paper)
- Main results (score %), Single / CAID / Single+CAID:
  - PaperBench, Claude Sonnet 4.5: 57.2 / 63.3 (2 engineers) / 66.8
  - PaperBench, MiniMax 2.5: 10.4 / 36.7 / 36.7
  - PaperBench, GLM 4.7: 38.0 / 45.4 / 48.5
  - Commit0-Lite, Claude Sonnet 4.5: 53.1 / 59.1 (4 engineers) / 59.5
  - Commit0-Lite, MiniMax 2.5: 42.3 / 57.0 / 57.0
  - Commit0-Lite, GLM 4.7: 42.8 / 46.5 / 46.5
  — [arXiv:2603.21489, Table 2, Sec. 3.6](https://arxiv.org/html/2603.21489v1) (paper; extracted from HTML)
- Isolation ablation: worktree isolation beats shared workspace (soft isolation) on both benchmarks (Commit0-Lite 59.1 vs 56.1; PaperBench 63.3 vs 55.5). Shared workspace on PaperBench was worse than the single agent (55.5 vs 57.2). — [arXiv:2603.21489, Table 3, Sec. 4.1](https://arxiv.org/html/2603.21489v1) (paper)
- Engineer-count scaling: "increasing the number of engineers does not monotonically improve the performance." Commit0-Lite improves from 2 to 4 engineers, then decreases at 8 engineers (no 8-engineer score in the extracted text). On PaperBench, going beyond 2 engineers gives "minimal gain" while runtime and cost rise steadily. — [arXiv:2603.21489, Sec. 4.2](https://arxiv.org/html/2603.21489v1) (paper)
- Failure statements in the paper: "sharing a workspace amplifies miscoordination" on PaperBench; excess parallelism "without reliable coordination degrades stability"; coarse or misaligned delegation can yield locally correct outputs that are "globally inefficient to integrate." Concurrent modification and merge conflicts are a primary failure mode "when these engineering primitives are not explicitly modeled." — [arXiv:2603.21489, Sec. 4.1, 4.2, 5.3, 6](https://arxiv.org/html/2603.21489v1) (paper)
- Verification-prompt ablation (Commit0 subset of 9 repos): Round-Manager Review 60.2% pass / 3689.1 s; Engineer Self-Verification 55.1% / 2243.9 s; Efficiency-Prioritised 54.0% / 1908.6 s. — [arXiv:2603.21489, Sec. 4.4](https://arxiv.org/html/2603.21489v1) (paper)
- Delegation on minitorch: CAID Run 1 8.7% pass, Run 2 34.3%, single agent 17.4%. — [arXiv:2603.21489, Sec. 4.3](https://arxiv.org/html/2603.21489v1) (paper; run-to-run variance is large)
- Iteration budget: doubling single-agent iterations from 100 to 200 gives marginal or negative change, so the gain is not just compute. — [arXiv:2603.21489, Sec. 3.7](https://arxiv.org/html/2603.21489v1) (paper)

### Inferences
- The "~4 agents" threshold in the research brief is a reasonable reading of the non-monotonic Commit0 curve (2 to 4 up, 8 down), but the paper does not state it as a rule. Treat "~4" as an informal reading, not a reported finding.
- The 2-run minitorch spread (8.7% vs 34.3% for the same method) suggests single-run results on small benchmarks are noisy.

### Gaps
- Abstract headline deltas (26.7 points PaperBench, 14.3 points Commit0) do not reproduce from the table (e.g. Sonnet 63.3-57.2 = 6.1; MiniMax PaperBench 36.7-10.4 = 26.3; Commit0 MiniMax 57.0-42.3 = 14.7). Cite the table, not the abstract, and flag the discrepancy.
- The 8-engineer score and the appendix on scaling the parallel execution (Appendix D, "Failure on Scaling the Parallel Execution") were not extracted; check the full PDF.
- No merge-conflict rate reported.

---

## Q4. Why do multi-agent LLM systems fail, and when is multi-agent worse than single-agent?

### Takeaway
The MAST study (Cemri et al., UC Berkeley, arXiv:2503.13657, NeurIPS 2025) annotated traces from 7 frameworks and found 14 failure modes in three categories. Specification and system design issues are the largest share (about 44%), followed by inter-agent misalignment (about 32%) and task verification (about 24%). The authors argue failures are mostly structural rather than a model-capability limit. Separately, CAID and Cognition both report that uncoordinated parallelism hurts, while Anthropic reports multi-agent wins only on breadth-first, high-value tasks.

### Cited Findings
- Taxonomy: 14 failure modes in three categories: (i) system design, (ii) inter-agent misalignment, (iii) task verification. Inter-annotator agreement kappa = 0.88. MAST-Data contains over 1,600 annotated traces. — [arXiv:2503.13657 abstract and sections](https://arxiv.org/abs/2503.13657); [NeurIPS 2025 poster](https://neurips.cc/virtual/2025/loc/san-diego/poster/121528) (paper; kappa and trace count from search summary, not verified in full text)
- Frameworks studied: MetaGPT, ChatDev, HyperAgent, AppWorld, AG2 (MathChat), Magentic-One, OpenManus. — [arXiv:2503.13657v3](https://arxiv.org/html/2503.13657v3) (paper)
- Per-mode share of traces (paper): FM-1.1 disobey task specification 11.8%; FM-1.2 disobey role specification 1.5%; FM-1.3 step repetition 15.7%; FM-1.4 loss of conversation history 2.8%; FM-1.5 unaware of termination conditions 12.4%; FM-2.1 conversation reset 2.2%; FM-2.2 fail to ask for clarification 6.8%; FM-2.3 task derailment 7.4%; FM-2.4 information withholding 0.85%; FM-2.5 ignored other agent's input 1.9%; FM-2.6 reasoning-action mismatch 13.2%; FM-3.1 premature termination 6.2%; FM-3.2 no or incomplete verification 8.2%; FM-3.3 incorrect verification 9.1%. Category sums (our addition, not stated by the paper): system design 44.2%, misalignment 32.35%, verification 23.5%. — [arXiv:2503.13657v3](https://arxiv.org/html/2503.13657v3) (paper; per-mode figures from extracted text)
- Central claim: "MAS failure is not merely a function of challenges in the underlying model." Gains of multi-agent systems on popular benchmarks are "often minimal." — [arXiv:2503.13657 abstract](https://arxiv.org/abs/2503.13657) (paper)
- Structural fixes with measured effect: ChatDev CEO-final-say workflow change +9.4% success; task-objective verification on ProgramDev +15.6%. — [arXiv:2503.13657v3](https://arxiv.org/html/2503.13657v3) (paper)
- Anthropic: multi-agent uses roughly 15x chat tokens (agents ~4x); "For economic viability, multi-agent systems require tasks where the value of the task is high enough to pay for the increased performance." Poor fit: tasks needing shared context or many inter-agent dependencies, "such as most coding tasks." — [Anthropic, multi-agent research system](https://www.anthropic.com/engineering/multi-agent-research-system) (author-reported)
- Anthropic failure modes: over-delegation ("spawning 50 subagents for simple queries"); duplicated work from vague instructions; endless searching; compounding errors that forced resumable checkpoints; non-deterministic runs hard to debug; rainbow deployments during updates; synchronous bottleneck where the lead cannot steer subagents and one slow subagent blocks the system. — [Anthropic, multi-agent research system](https://www.anthropic.com/engineering/multi-agent-research-system) (author-reported)
- Cognition, "Don't Build Multi-Agents": "Share context, and share full agent traces, not just individual messages." "Actions carry implicit decisions, and conflicting decisions carry bad results." Flappy Bird example: one subagent built a Mario-style background, another a bird that did not match, and the final agent had to reconcile. Recommends single-threaded linear agents by default; says parallel multi-agent collaboration may become viable later. — [Cognition, "Don't Build Multi-Agents"](https://cognition.com/blog/dont-build-multi-agents) (author-reported; the fetch was redirected from cognition.ai; the post date is unverified)

### Inferences
- MAST's categories line up with the Cursor and CAID reports: the dominant failures are coordination and verification, not raw code generation.
- Cognition's argument and CAID's "globally inefficient to integrate" point the same way: parallel agents with implicit, unshared decisions create integration cost that is not visible in per-task scores.
- Anthropic's "poor fit for most coding tasks" conflicts with CAID's coding-benchmark gains. The two results are about different task shapes (breadth-first research vs dependency-structured code), and the sources do not reconcile them.

### Gaps
- MAST does not give per-framework breakdowns in the extracted text, and does not report which frameworks are multi-agent-worse-than-single-agent.
- No source found that directly quantifies the cases where multi-agent is worse than single-agent on coding tasks other than CAID's Commit0 at 8 engineers and minitorch run variance.

---

## Q5. What do Anthropic, OpenAI (Codex), Cognition, Google (Jules), GitHub (Copilot agent), Factory, Replit, and practitioners report about parallel coding agents?

### Takeaway
Vendor documentation mostly recommends parallel agents on non-overlapping scopes and isolates each task (sandbox or worktree). Practitioner write-ups agree that worktrees prevent file collisions but move the problem to merge time, semantic mismatch, and human review. Review is repeatedly described as the bottleneck. Only anecdotal numbers exist. Vendor data for Cognition, Jules, GitHub Copilot agent, Factory and Replit was not retrieved.

### Cited Findings
- OpenAI: parallel tasks on non-overlapping scopes are "safe, fast, and the pattern Codex is designed for"; overlapping files "invite conflicts." — [OpenAI, Introducing Codex](https://openai.com/index/introducing-codex/) (author-reported; the quoted line is from a secondary training piece and should be checked against the primary post)
- OpenAI usage: an arXiv paper reports that nearly 28.6% of OpenAI users managed five or more concurrent agents at some point. — [arXiv:2606.26959, "The Shift to Agentic AI: Evidence from Codex"](https://arxiv.org/pdf/2606.26959) (secondary search snippet only; not verified)
- Practitioners: git worktrees "isolate writes but not semantics"; mismatched naming or duplicate helpers surface at merge or review time, not as conflict markers. — [DEV Community posts on worktrees for parallel agents](https://dev.to/jcamarate/claude-code-worktrees-parallel-agents-without-the-conflicts-3fnl) (anecdotal)
- Practitioner report of ten agents on one release: 3 merge conflicts, all in one file (cli/main.py), all "keep both" conflicts despite structurally identical edits. — [Bernstein, "ten agents one release"](https://bernstein.readthedocs.io/en/latest/blog/ten-agents-one-release/) (anecdotal; single project's report)
- Review bottleneck: "three chats produce faster than one person can review." — [DEV Community, "agentic drift"](https://dev.to/helgesverre/agentic-drift-its-hard-to-be-multiple-developers-at-once-4872) (anecdotal)
- Housekeeping: stale worktrees accumulate; one author reports about 20 stale worktrees after three weeks. — [Medium, "git worktrees the secret weapon"](https://medium.com/@mabd.dev/git-worktrees-the-secret-weapon-for-running-multiple-ai-coding-agents-in-parallel-e9046451eb96) (anecdotal)
- Mitigations cited by practitioners: partition module ownership before spawning agents; merge main frequently so conflicts stay small; pre-merge simulation tools (e.g. Clash, three-way merge between worktrees). — [DEV Community, "how I run 20 Claude Code agents in parallel"](https://dev.to/gaganaryan/how-i-run-20-claude-code-agents-in-parallel-without-git-conflicts-4hmg) (anecdotal; tool claims unverified)

### Inferences
- The practitioner consensus is that scope partitioning is doing most of the work. Automated tooling is early.
- Review capacity, not agent count, is the throughput limit in the practitioner accounts. This matches the Cursor "one gate" lesson at a different layer (human review instead of an integrator agent).

### Gaps
- Not researched: Cognition/Devin multi-agent product data, Google Jules, GitHub Copilot coding agent, Factory, Replit. No measured results for these were retrieved.
- The practitioner evidence is all single-author anecdotes; no systematic 2026 survey was found.

---

## Q6. Published results on agents resolving their own merge conflicts, optimistic concurrency, or landing through a merge queue

### Takeaway
Only Cursor reports optimistic concurrency for agent writes (with mixed results: less overhead, "didn't eliminate confusion"). Only Cursor and CAID report agents handling merge or conflict resolution, and in both cases the central integrator was either a bottleneck (Cursor) or the manager was the single point of delegation quality (CAID). No source found reports a merge queue for agent-authored PRs, or a measured agent-driven conflict-resolution success rate.

### Cited Findings
- Optimistic concurrency: reads free, writes fail on stale state; reduced overhead but "didn't eliminate confusion." — [Cursor, Scaling long-running autonomous coding](https://cursor.com/blog/scaling-agents) (author-reported)
- Workers resolving their own merge conflicts once the integrator was removed; "accept some moments of turbulence and let the system naturally converge." — [Cursor, Self-driving codebases](https://cursor.com/blog/self-driving-codebases) (author-reported; no conflict rate given)
- CAID: "branch-and-merge" coordination; the manager merges and reassigns; CAID's effectiveness is bounded by manager delegation quality and task modularity. — [arXiv:2603.21489](https://arxiv.org/html/2603.21489v1) (paper; the bound is from a secondary summary)
- Cursor claims PR-level metrics beyond the 35% figure are not published. — [Cursor, third era](https://cursor.com/blog/third-era) (secondary)

### Inferences
- Optimistic concurrency at the state-file level is not equivalent to optimistic concurrency at the git level. No source compares them.
- A merge queue that bisects failing batches is a plausible mitigation for the "per-commit correctness" bottleneck Cursor described, but no source tests it.

### Gaps
- No published measurement of agent merge-conflict resolution accuracy.
- No published merge-queue results for agent-authored PRs.
- The Cursor "self-driving codebases" essay was fetched once; its statements on merging PRs are the company's stated direction, not a measured result.

---

## Source list (primary unless marked)

- Cursor, "Scaling long-running autonomous coding" (Wilson Lin, 2026-01-14): https://cursor.com/blog/scaling-agents (author-reported; fetched via summarising model)
- Cursor, "Self-driving codebases": https://cursor.com/blog/self-driving-codebases (author-reported; fetched via summarising model)
- Cursor, "The third era" (Truell, 2026-02-26): https://cursor.com/blog/third-era (secondary for the 35% figure)
- Geng and Neubig, "Effective Strategies for Asynchronous Software Engineering Agents," arXiv:2603.21489: https://arxiv.org/abs/2603.21489 and https://arxiv.org/html/2603.21489v1
- Cemri et al., "Why Do Multi-Agent LLM Systems Fail?", arXiv:2503.13657 (v3): https://arxiv.org/html/2503.13657v3 ; NeurIPS 2025 poster: https://neurips.cc/virtual/2025/loc/san-diego/poster/121528
- Anthropic, "How we built our multi-agent research system": https://www.anthropic.com/engineering/multi-agent-research-system (date unverified)
- Cognition, "Don't Build Multi-Agents": https://cognition.com/blog/dont-build-multi-agents (date unverified)
- OpenAI, "Introducing Codex": https://openai.com/index/introducing-codex/
- OpenAI Codex docs, Worktrees: https://developers.openai.com/codex/app/worktrees
- arXiv:2606.26959, "The Shift to Agentic AI: Evidence from Codex" (search snippet only; unverified)
- Practitioner write-ups (anecdotal): DEV Community, Bernstein docs, Medium, and the DEV "agentic drift" post linked in Q5.

## Overall gaps

- Vendors not researched: Cognition/Devin product data, Google Jules, GitHub Copilot coding agent, Factory, Replit.
- 2023-2024 systems (MetaGPT, ChatDev original papers, AutoGen, Magentic-One original results) were not pulled directly; their only numbers here come through MAST.
- No independent replication of any Cursor result was found.
- No measured merge-queue or agent merge-conflict-resolution results found.
