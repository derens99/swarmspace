# Merge Queues, Speculative CI, Conflict Prediction, and Semantic Merge

Research date context: sources checked in the session of 2026-12-09. Each source's publication date is given where the fetched text showed it; otherwise "date not shown". Items marked **[unverified]** come only from search-result snippets or vendor marketing and were not confirmed against a primary document. Items marked **[gap]** were not found in this pass.

Calls made: 6 searches, 8 page fetches (several failed or returned partial text, noted below). Coverage is thinner than the brief asks for, especially Meta's land system, Google's internal pipeline, Bors batching internals, and the semantic-merge tools other than Mergiraf and LastMerge.

---

## 1. How Bors/Homu, Zuul, GitHub merge queue, Mergify, Graphite, Aviator, and SubmitQueue work

### Takeaway
Serial-green systems (Bors, GitHub merge queue, Zuul's dependent pipeline) keep trunk green by testing each candidate on top of the queue ahead of it, so the queue head is always validated against the exact state it will land on. Uber's SubmitQueue (EuroSys 2019) is the only primary paper here that describes speculation over many possible outcomes and a learned success model; its throughput numbers could not be verified in this pass.

### Cited Findings
- Zuul dependent pipeline runs jobs in parallel by speculative execution: it "assumes that all jobs will succeed and tests them in parallel accordingly"; if a change fails, changes that relied on it are retested without it — [Zuul Project Gating](https://zuul-ci.org/docs/zuul/latest/gating.html) (page fetched; current docs, version not confirmed from the fetch).
- Zuul window: each queue starts at 20 changes by default; grows by one per successful merge; is halved on each failure. Each project queue keeps its own window. Independent pipelines have unlimited windows and do not share queues — [Zuul Project Gating](https://zuul-ci.org/docs/zuul/latest/gating.html).
- Zuul shared queues: projects placed in a shared queue inside a dependent pipeline have changes ahead in the queue present in their jobs; a pipeline may have many shared queues so unrelated projects do not interfere — [Zuul Project Gating](https://zuul-ci.org/docs/zuul/latest/gating.html).
- GitHub merge queue: each queued PR is combined with the latest base and the PRs ahead of it and validated on a temporary branch with a special prefix; PRs merge FIFO once required checks pass; when a failing status arrives for an entry, that entry is removed and the rest are rebuilt — [GitHub docs, managing a merge queue](https://docs.github.com/en/enterprise-server@3.20/repositories/configuring-branches-and-merges-in-your-repository/configuring-pull-request-merges/managing-a-merge-queue) (search snippet; the GitHub.com page did not expose the grouping details on fetch).
- GitHub merge queue removal reasons (GitHub.com doc fetched): CI reports test failures for a merge group; timeout awaiting CI per configured setting; user removal via API/UI; unresolved branch-protection failure — [GitHub docs, merging a PR with a merge queue](https://docs.github.com/en/pull-requests/how-tos/merge-and-close-pull-requests/merging-a-pull-request-with-a-merge-queue). Batch size, group size, and wait-time settings are in the "managing a merge queue" article, which was not fetched **[gap]**.
- Bors: after review a developer comments `bors r+`; Bors merges into a staging branch, runs the test suite, and if staging passes it is copied to the main branch. Stated goal: developers can expect tests to pass when checking out main — [bors.tech](https://bors.tech/). The page says the public bors-ng instance is being phased out in favor of GitHub merge queues. Batching and bisection details were not on the page **[gap]**.
- Uber SubmitQueue: presents a single queue where every change is enqueued, performs its build steps, and merges into mainline only if they succeed; uses a probabilistic model of success plus a greedy best-first search to choose which speculative builds to run, reusing builds from earlier speculations. Search-snippet claim: before SubmitQueue one iOS mainline was green only 52% of the time — [Uber blog, Keeping master green at scale](https://www.uber.com/blog/research/keeping-master-green-at-scale) (page returned 404 on fetch; the claim is **[unverified]** from search snippet only). The EuroSys 2019 PDF (lethain.com mirror) exceeded the fetch size limit **[gap]**. Adrian Colyer's summary is at [blog.acolyer.org, 2019-04-18](https://blog.acolyer.org/2019/04/18/keeping-master-green-at-scale/) (secondary).
- Uber follow-up: "CI at Scale: Lean, Green, and Fast" (arXiv 2501.03440, January 2025 per arXiv id) reportedly improves SubmitQueue resource use and build prioritization — [arXiv:2501.03440](https://arxiv.org/abs/2501.03440v1) (abstract surfaced by search; not read in full **[unverified]** for numbers).
- Mergify (vendor llms.txt): a GitHub stack can enter the merge queue; members merge lowest-first, each tested against the state it will actually land in — [mergify.com/llms.txt](https://mergify.com/llms.txt). Vendor claim.
- Aviator (vendor docs): for stacked PRs, validates the stack as a single PR then merges; default sequential mode updates only the top PR with mainline, runs CI, then merges the stack — [Aviator docs, merging stacked PRs](https://docs.aviator.co/mergequeue/how-to-guides/merging-stacked-prs). Vendor claim.
- Graphite (vendor blog): traditional queues rebase and retest each PR in a stack independently; its stack-aware queue runs CI on the stack head — [graphite.com, first stack-aware merge queue](https://graphite.com/blog/the-first-stack-aware-merge-queue). Vendor claim, not independently verified.

### Inferences
- Zuul's window-halving policy is a concrete form of adaptive speculation depth: failure rate controls how many speculative builds are in flight. An LLM-agent landing system can reuse this directly.
- GitHub's merge queue, Bors, and Zuul share the same invariant: the head of the queue is tested on the exact future trunk state. The difference is batching and how many speculations run in parallel.
- Speculation trees (SubmitQueue) and windows (Zuul) both trade compute for latency. No source here gives a reliable throughput multiplier.

### Gaps
- Speculation-tree structure, bisection after batch failure, and reported throughput numbers from the EuroSys 2019 paper: not extracted (PDF too large for fetch). Need a second attempt via the ACM DL or a smaller mirror.
- Bors batching/bisection internals: not on bors.tech; needs the Bors-ng Getting Started or source.
- GitHub merge queue batch/group settings: need "managing a merge queue" on docs.github.com (GitHub.com version not fetched).
- Meta land system: not found (see section 2).

---

## 2. How large organisations keep trunk green (Google TAP, Meta, others) and where they accept fix-forward

### Takeaway
Google runs presubmit testing per change and defers full monorepo testing to batched postsubmit runs, ranking targets by failure likelihood. This is an explicit trade: not every commit is fully tested before it lands. Meta's land and predictive-test-selection mechanisms were not verified in this pass **[gap]**.

### Cited Findings
- TAP (Google's CI platform) performs presubmit testing before code is submitted and postsubmit testing after — [ICST 2026 draft, "Taming the Variants" (hackthology.com mirror)](https://hackthology.com/pdfs/icst-2026.pdf). Piper is named as Google's version control system in the same source.
- "What Breaks Google?" (Research at Google): full pre-submission runs are infeasible in a monorepo on latency and compute, so more comprehensive testing is batched after submission; TAP Postsubmit uses a scheduling algorithm that ranks targets by likelihood to fail — [research.google, "What Breaks Google?"](https://research.google/pubs/what-breaks-google/). Date: noted as 2023 in the search summary; not confirmed from the page.
- Google Cloud change-management docs describe presubmit tests as checks that run before changes are submitted in a directory; the monorepo is described as having millions of source files — [docs.cloud.google.com, approach to change](https://docs.cloud.google.com/docs/cloud-approach-to-change). Scope limited to descriptive statements.
- Meta: Sapling is described by Meta as a source control system emphasizing usability and scalability — [Meta engineering, Sapling (2022-11-15 per URL)](https://engineering.fb.com/2022/11/15/open-source/sapling-source-control/). No source on Meta's land system or predictive test selection was retrieved **[gap]**.
- Fix-forward vs serial green: the sources above show Google accepting post-submit detection of failures (TAP Postsubmit). Bors and GitHub merge queue enforce serial green. Where Google's exact policy on rollbacks is, no source was found **[gap]**.

### Inferences
- Google's model implies a two-tier invariant: presubmit guards the change, postsubmit detects escapes and assigns them to owners. This maps to an LLM-agent system as "cheap presubmit per agent, batched full-suite postsubmit on trunk with automatic revert or quarantine."

### Gaps
- Meta land/merge pipeline, predictive test selection (Meta published work on this, but not retrieved), Shopify/Stripe/Microsoft equivalents.
- Google's rollback policy and the exact "fix forward" criteria.

---

## 3. Independence / affected-target prediction for parallel landing

### Takeaway
The sources retrieved describe how queues decide ordering and grouping, not how two changes are proven independent. Zuul's shared-queue configuration is a manual declaration of dependency. Build-graph-based affected-target analysis (Bazel-style) and Google's ranking are the mechanisms most likely to be used for independence, but this pass did not retrieve primary text for them **[gap]**.

### Cited Findings
- Zuul: independence is expressed by placing projects in separate shared queues; unrelated projects do not interfere — [Zuul Project Gating](https://zuul-ci.org/docs/zuul/latest/gating.html).
- Brun et al. (below): independence is decided empirically by merging and building; "merges that can be combined safely are not flagged" — [Brun et al., TSE 2013 abstract](https://homes.cs.washington.edu/~mernst/pubs/vc-conflicts-tse2013-abstract.html).
- Uber SubmitQueue: learned success probability used to pick builds — see section 1 **[unverified details]**.

### Inferences
- Two practical independence signals for agents: (a) disjoint affected build targets from a dependency graph, and (b) textual disjointness. Neither is sufficient alone; Brun et al. show textually disjoint merges can still break builds.

### Gaps
- Bazel/build-graph affected-target analysis primary sources: not retrieved.
- Quantitative precision of any independence predictor: not found.

---

## 4. Semantic / structured merge tools (Mergiraf, IntelliMerge, jDime, FSTMerge, SemanticDiff, Spork, Git rerere, merge drivers, union merge)

### Takeaway
Structured merge tools exist and have been measured against each other, but the evidence is small-scale and mostly comparative. The LastMerge paper reports generic (language-agnostic) structured merge performs comparably to language-specific tools, with no significant accuracy impact. Only Mergiraf and LastMerge were examined in detail; the other tools were not searched **[gap]**.

### Cited Findings
- LastMerge paper (arXiv 2507.19687), submitted 2025-07-25: "no evidence that generic structured merge significantly impacts merge accuracy"; roughly 10% difference rate between Java-specific tools and their generic counterparts, largely attributed to avoidable implementation details; LastMerge reports 15% fewer false positives than jDime; Mergiraf reports 42% fewer false negatives than Spork; runtime described as comparable; number of merge scenarios not stated in the fetched text — [arXiv:2507.19687](https://arxiv.org/abs/2507.19687).
- Mergiraf: a syntax-aware git merge driver; its site describes it as aware of the trees in files, using line-based merge first and falling back to tree-based work when line merge produces duplicate keys — [mergiraf.org](https://mergiraf.org/). Language count and conflict-reduction numbers were not on the page (fetch) **[gap]**.
- Mergiraf real-world anecdote: LWN reports a run on Linux kernel merge conflict history: 6,987 still conflicting, 428 resolved successfully — [LWN.net](https://lwn.net/SubscriberLink/1042355/434ad706cc594276/) (search summary only **[unverified]**; denominator and method not confirmed).
- MergirafSemi (arXiv 2608.11345): semistructured variant evaluated against Mergiraf, diff3, and S3M for accuracy and runtime on real projects — [arXiv:2608.11345](https://arxiv.org/pdf/2608.11345) (abstract only, numbers not extracted).
- Schesch et al., "Evaluation of Version Control Merge Tools" (arXiv 2410.09934): broad benchmark of merge tools; Mergiraf-specific figures not seen in excerpt — [arXiv:2410.09934](https://www.arxiv.org/pdf/2410.09934).
- Brun et al. (below): textually clean merges that fail to build/test are a distinct conflict class.

### Inferences
- The measured wins of structured merge are in the tens of percent on false positives or negatives and are not a 10x change. For an agent system, structured merge reduces spurious textual conflicts, but cannot catch build or test breakage.
- Git rerere, union merge, and merge drivers were not evaluated here; their behaviour should be checked against `git help rerere` and gitattributes docs before use.

### Gaps
- IntelliMerge, jDime, FSTMerge, SemanticDiff, Spork primary descriptions: not retrieved.
- Git rerere and union merge: not retrieved.
- Mergiraf's own conflict-count evaluation: not found.

---

## 5. Jujutsu, Pijul/Darcs, and Sapling versus Git for concurrent landing

### Takeaway
Jujutsu's first-class conflicts and operation log are the most directly relevant features: a rebase completes even when conflicted, conflicts are stored logically and can be resolved later, and every repo operation is reversible. Pijul's commuting-patch model is a theoretical alternative whose merge claims are self-reported. Sapling's relevance is mainly its stacked-diff workflow, with no verified details on its landing system.

### Cited Findings
- Jujutsu conflicts: "Jujutsu can record conflicted states in commits"; conflicts are stored as a logical representation, not marker text; arbitrary-sided conflicts are supported; descendant auto-rebase is enabled; a conflicting rebase still succeeds, and conflicted commits can be further rebased or merged; resolution can be postponed; marker styles include default, snapshot, and git diff3 (git style supports two sides only) — [docs.jj-vcs.dev, conflicts](https://docs.jj-vcs.dev/latest/conflicts/) (fetched; version/date not shown).
- Jujutsu operation log: records every repo-changing operation, supports `jj op log` and `--at-op` to view past state, and restoring an operation rewinds the whole repo; concurrency between operations is handled by merging the op log — search snippets from [docs.rs jj-cli 0.41.0 conflicts doc](https://docs.rs/crate/jj-cli/0.41.0/source/docs/technical/conflicts.md) and [jj operation log man page](https://man.archlinux.org/man/jj-operation-log.1.en) **[partially unverified; the main op-log page was not fetched]**.
- Darcs: stores patches linearly and computes whether adjacent patches commute; commutation can fail and must fail in some cases (Roundy, 2009) — [Roundy, theory of patches 2009](https://www.cs.tufts.edu/~nr/cs257/archive/david-roundy/theory-patches-2009.pdf). Darcs 1.x had exponential merge cost for some conflicts; darcs-2 semantics targeted this — [Wikipedia, Darcs](https://en.wikipedia.org/wiki/Darcs) (secondary).
- Pijul manual claims conflicting changes always commute in Pijul but never in Darcs; describes itself as a mostly formally correct version of Darcs' theory with a new merge algorithm — [pijul.org, why Pijul](https://pijul.org/manual/why_pijul). **Self-reported**, not independently evaluated.
- Sapling: Meta describes it as emphasizing usability and scalability — [Meta engineering](https://engineering.fb.com/2022/11/15/open-source/sapling-source-control/). A third-party blog says it suits the stacked-diff workflow **[unverified]**.

### Inferences
- For a multi-agent landing system, jj's "conflicted commit can be stored and resolved later" lets a landing queue rebase a stack and defer conflict resolution to an agent or human, instead of blocking the queue. This is the closest existing mechanism to what is needed.
- Pijul's commutation model is conceptually relevant to independence prediction (patches that commute need no serial test), but its practical scale and CI integration were not verified.

### Gaps
- Pijul formal merge semantics and performance: not retrieved beyond the manual claim.
- Sapling land/stack implementation: not retrieved.
- Jujutsu operation-log concurrency design doc: not fetched directly (concurrency.md appeared in search results only).

---

## 6. Semantic (build/test) conflicts and early-detection tools

### Takeaway
Brun et al. show that textually clean merges frequently break builds or tests, and that these build/test conflicts persist across changesets. Their tool Crystal detects them by actually merging and building in the background. Numbers beyond system count and LOC were not verified; a secondary claim on persistence (11 days, 23 changesets) is unverified.

### Cited Findings
- Brun, Holmes, Ernst, Notkin, "Early detection of collaboration conflicts and risks," IEEE TSE vol. 39 no. 10, Oct 2013, pp. 1358–1375. Nine open-source systems, 3.4 million lines of code; conflicts are frequent and persistent, and appear both as textual overlaps and as build/test failures — [TSE 2013 abstract](https://homes.cs.washington.edu/~mernst/pubs/vc-conflicts-tse2013-abstract.html) (fetched). Full PDF: [tse_2013_brun.pdf](https://www.cs.ubc.ca/~rtholmes/papers/tse_2013_brun.pdf) (not fetched for numbers).
- Earlier work: Brun et al., FSE 2011, "Proactive detection of collaboration conflicts" — [fse_2011_brun.pdf](https://cs.ubc.ca/~rtholmes/papers/fse_2011_brun.pdf) (not fetched).
- Crystal method: runs the merge in the background, builds the merged code, runs tests; merges that combine safely are not flagged; textually clean merges that fail to build or test are reported. The tool demo notes Microsoft was developing a similar tool for a centralized VCS — [Brun11fse tool demo](https://people.cs.umass.edu/~brun/pubs/pubs/Brun11fse-tool-demo.pdf) (search summary).
- Persistence: a secondary slide deck summary reports build/test conflict relationships persisted for 11 days and spanned 23 changesets on average — [Crystal slides, vt.edu](https://courses.cs.vt.edu/cs6704/spring21/presentations/Crystal.pdf) **[unverified; secondary; not confirmed in the TSE paper]**.
- Palantír: not searched **[gap]**. Microsoft speculative merging beyond the Crystal tool demo: not searched **[gap]**.

### Inferences
- The speculative merge-and-build idea in Crystal is the same mechanism as a speculative merge queue, applied to pairs of developer branches rather than a single trunk. It is the right model for detecting semantic conflicts between agents before they reach the queue.
- Because Brun et al. measured conflicts on human-paced histories, the rate under many concurrent LLM agents is unknown; this is an inference, not a finding.

### Gaps
- Palantír, Microsoft's speculative merge work beyond the demo, and Crystal's numeric precision/recall: not retrieved.

---

## Source dates and reliability notes
- Uber EuroSys 2019: 2019 (paper; blog summary date not checked against fetch).
- Acolyer summary: 2019-04-18 (secondary).
- LastMerge arXiv: 2025-07-25 (v1).
- Brun TSE: 2013-10.
- Zuul, GitHub docs, Jujutsu docs, Bors site, Pijul manual, Mergiraf site: current docs as fetched; no version or date shown in fetched text.
- Vendor sources (Aviator, Mergify llms.txt, Graphite): vendor marketing; treat as unverified.
- Several fetched pages returned partial or secondary content. Where a number appears, the source text was read directly unless marked [unverified].
