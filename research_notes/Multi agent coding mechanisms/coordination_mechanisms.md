# Coordination Mechanisms for Many LLM Coding Agents on One Codebase

Scope note: this pass used about 14 search calls, with no full-text fetches. Most claims rest on search-result snippets, and each is flagged as such where that matters. Classic-literature claims that I did not search for are marked "not searched" and carry no citation. Treat all LLM-agent numbers as preprint-level until checked against the paper.

## 1. Stigmergy (indirect coordination through the shared environment)

### Takeaway
Human open-source teams coordinate largely through the work product itself, with little explicit discussion. For LLM agents, the repository is the obvious shared environment. Several 2026 preprints test stigmergic designs, but they mostly report that shared state alone does not prevent collisions on shared files, so locks, merge gates or provenance are needed as group size grows.

### Cited Findings
- Crowston and Bolici/Howison argue that the work product coordinates FLOSS developers implicitly, and call the scarcity of overt coordination the "coordination paradox". Their 2016 article analyses two FLOSS projects and proposes a hybrid of implicit and explicit coordination. — [Crowston, stigmergy paper](https://crowston.syr.edu/sites/default/files/stigmergy-short.pdf); [Cognitive Systems Research 2016 record](https://eld.bl.uk/catalog/100136663221_0x000001) (snippet only, full text not read)
- A 2026 ESEM paper (PASC) studies two homogeneous LLM agents sharing one Docker container and Git tree. It reports that active interference rises several-fold with two agents, so larger groups need extra coordination. — [ESEM 2026 PDF](https://drops.dagstuhl.de/storage/00lipics/lipics-vol394-esem2026/LIPIcs.ESEM.2026.18/LIPIcs.ESEM.2026.18.pdf) (snippet only)
- A replication study reports that language-model agents sharing a writable store coordinate through it without being told it is shared. — [Unprompted coordination through shared memory](https://arxiv.org/pdf/2611.12412)
- A 2026 preprint proposes agents leaving intent annotations in code so later agents can read the reasoning behind it. It also proposes decaying quality signals so stale signals do not dominate, and claims implicit coordination through shared state beats explicit hierarchical control. The specific paper's URL was not captured. Claim is unverified.
- ParallACT (a 155-instance benchmark from a decentralised-coding paper) frames the human analogy: a developer can infer a colleague's goals from commit history and avoid interference. — [Decentralized Multi-Agent Coordination and Communication in Shared Codebases](https://arxiv.org/pdf/2611.00314)
- SwarmCity uses markdown files and pheromone trails that evaporate unless reinforced. This is a project README, not a peer-reviewed study. — [github.com/MikeHLee/SwarmCity](https://github.com/MikeHLee/SwarmCity)
- A git-native tool, "grite", stores task claims in git refs so they travel with fetch and push. Its authors argue current tools offer no mutual exclusion. The source URL was not captured.

### Inferences
- Repository equivalents of pheromones are: TODO/claim markers, intent or lease files, and recent-edit heat maps computed from git history. The 2026 sources suggest these help only if they are read at write time and expire.
- Traces carry no mutual exclusion, so stigmergy is a complement to leases or merge gates, not a replacement.

### Gaps
- Original Grassé (1959) and ant colony optimisation literature were not searched. No citation given.
- Elliott's work on stigmergic collaboration was not searched.
- No 2023-2026 study found that directly measures pheromone-style decay on code collisions with LLM agents, beyond the snippet-level claims above.

## 2. Blackboard systems and tuple spaces

### Takeaway
Blackboard coordination has a 2025 revival for LLM multi-agent systems. Several preprints report gains on their own benchmarks, but none was tested on concurrent code editing. Tuple spaces (Linda) were not searched.

### Cited Findings
- Salemi et al. (arXiv 2510.01285) propose a blackboard in which a central agent posts a task and subordinate agents decide whether to contribute. The authors report 13%-57% relative end-to-end improvements over strong baselines on data-discovery benchmarks. — [arXiv 2510.01285](https://arxiv.org/pdf/2510.01285)
- Han (arXiv 2507.01701) proposes a control unit, a blackboard and role agents, with a critic and a conflict-resolver on the board. — [arXiv 2507.01701](https://arxiv.org/pdf/2507.01701)
- AISAC (arXiv 2511.14043) uses a database-backed blackboard scoped by user, task and named slot, and describes it as a revival of the classical pattern. — [arXiv 2511.14043](https://arxiv.org/pdf/2511.14043)
- Blackboard-style shared state in CodeCRDT (arXiv 2510.18893) reports a 25% runtime gain and a 7.7% drop in code quality, scored by LLM judges with no human validation baseline. — [arXiv 2510.18893](https://arxiv.org/pdf/2510.18893)

### Inferences
- Blackboard designs fit the "posting slots" pattern: a slot per module or file scope, with agents claiming slots. That is a direct bridge to the partitioning work in section 4.

### Gaps
- Hearsay-II and BB1 (1970s-80s) were not searched; background knowledge only, no citation.
- Linda / tuple spaces were not searched. No LLM-era tuple-space coding study was found in this pass.
- None of the blackboard papers above evaluates concurrent writes to the same file.

## 3. Contract net protocol, auctions and market-based allocation

### Takeaway
Contract Net (Smith, 1980) has been ported to LLM agent systems in 2025-2026 preprints. Those ports use LLM-generated bids and do not yet measure interference on shared code. Market-based robotics surveys (Dias et al., 2006) are the main classical reference. I found no LLM-agent work where agents bid for exclusive code regions.

### Cited Findings
- Contract Net: a manager announces a task, contractors bid, the manager awards, and the winner reports back. The original protocol is credited to Reid G. Smith in 1980. — [Wikipedia: Contract Net Protocol](https://www.Wikipedia.org/wiki/Contract_Net_Protocol); [Hitchhiker's Guide to Agentic AI survey](https://arxiv.org/pdf/2606.24937) (secondary)
- LLM-MR-CNP (2026, mobile edge computing) adds multi-round proposal refinement. The final award depends on validated feasibility and objective utility, not LLM confidence. — [arXiv 2608.12371](https://arxiv.org/pdf/2608.12371)
- COALESCE (2025) on skill-based outsourcing among LLM agents notes that LLM skills are qualitative and probabilistic, which makes bidding on uncertain-outcome tasks hard. — [arXiv 2506.01900](https://arxiv.org/pdf/2506.01900)
- Dias, Zlot, Kalra and Stentz, "Market-Based Multirobot Coordination: A Survey and Analysis", Proc. IEEE 94(7), 2006, pp. 1257-1270. Abstract and bibliographic data confirmed; full text not read. — [CMU RI page](https://www.ri.cmu.edu/publications/market-based-multirobot-coordination-a-survey-and-analysis)
- A newer systematic survey of market approaches to multi-robot task allocation (J. Intell. Robot. Syst., 2022, DOI 10.1007/s10846-022-01803-0). — [Springer](https://link.springer.com/10.1007/s10846-022-01803-0)

### Inferences
- Bidding on tasks is weaker than bidding on resources. The relevant resource here is a file or symbol lock, so a contract-net variant where the "task" is an exclusive lease on a scope is a plausible design. This is my inference, not a published result.

### Gaps
- Combinatorial auctions were not searched.
- No LLM-agent paper found that uses auctions to allocate code regions. Unverified absence, as only one query was run.
- Full text of Dias et al. 2006 was not read, so its taxonomy is unverified here.

## 4. Task decomposition to minimise coupling

### Takeaway
This is the most active area for LLM coding agents in 2026. Several preprints partition tasks by file or dependency structure and coordinate only at overlap boundaries. Their reported gains are preprint-level and vary by benchmark. Parnas and design structure matrices (DSM) were not searched in depth.

### Cited Findings
- STORM (arXiv 2605.20563, May 2026): a manager splits a task into sub-tasks with disjoint primary file sets and checks each write against file versions, flagging direct conflicts and stale dependencies. The authors note that disjoint assignments reduce but do not eliminate conflicts, since agents touch shared utilities and imports. — [arXiv 2605.20563](https://arxiv.org/pdf/2605.20563.pdf)
- CoCoder (NeurIPS 2026, "When Parallelism Pays Off"): builds static dependency graphs, isolates hub files, partitions by community detection and schedules by dependency. The authors report up to 2.10x wall-clock speedup and up to 35% lower API cost, with the largest gains in dependency-dense projects. — [NeurIPS 2026 poster](https://neurips.cc/virtual/2026/poster/148594)
- NP-Bench (arXiv 2610.07261): a benchmark for whether N parallel agents merge cleanly. It measures clean-merge success, wasted work and scope compliance, and builds on disjoint partitioning and topological merge over declared code scopes. — [arXiv 2610.07261](https://arxiv.org/pdf/2610.07261)
- Async SWE agents (Geng and Neubig, arXiv 2603.21489): gives a concrete failure. One agent renames a function while another writes code that still calls the old name. Each branch looks correct alone and the merge fails. Uses git worktrees for physical separation. — [arXiv 2603.21489](https://arxiv.org/pdf/2603.21489)
- CooperBench (arXiv 2601.13295, Stanford and SAP): over 600 tasks, 12 libraries, two agents each implementing a different feature. Success averaged about 30% lower with two agents than when one agent did both. The HTML version reports 25% for GPT-5 and Claude Sonnet 4.5 in cooperation. Messaging between agents had almost no effect. A third-party blog reports that the paper's evaluation auto-resolves trivial merge conflicts; this is unverified secondary reporting. — [arXiv HTML](https://arxiv.org/html/2601.13295)
- The Specification Gap (arXiv 2603.24284): reports two-agent integration accuracy falling from 58% to 25% as spec detail is removed. — [arXiv 2603.24284](https://arxiv.org/pdf/2603.24284) (snippet only)

### Inferences
- Partition by file is necessary but not sufficient. The hard cases are shared interfaces, utilities and imports, which is where CooperBench-style failures appear. A hub-file policy (CoCoder) or a serialised interface-change step is the likely fix.
- Interface specs written before parallel work (the specification-gap result) look like a precondition for parallel safety.

### Gaps
- Parnas (1972) information hiding and design structure matrix work were not searched in depth. Background only, no citation.
- No study found that measures how well predicted file overlap matches actual conflicts across many runs.

## 5. Human practices for safe concurrent change, and empirical software engineering

### Takeaway
Empirical evidence links ownership and team structure to defects, but the links are contested. The main human practices for safe concurrent change are small changes integrated often, and expand/contract (parallel change) for interface edits. Those practices have not been measured against LLM agents.

### Cited Findings
- Socio-technical congruence (Cataldo, Herbsleb et al.): coordination requirements from technical dependencies should match coordination activity. Congruence is associated with faster completion in the original studies. A 2021 longitudinal study (Mauerer et al.) tested congruence against bugs and churn, and the authors note Conway's law is hard to test directly and that the effect depends on context. — [arXiv 2105.08198](https://arxiv.org/pdf/2105.08198); original Cataldo paper candidate: [NSF PAR 10038372](https://par.nsf.gov/servlets/purl/10038372) (identity not confirmed)
- Bird et al. (Windows Vista and 7): ownership measures, including number of low-expertise contributors and the top owner's share, are related to pre- and post-release defects. Greiler, Herzig and Czerwonka replicated on four Microsoft products and confirmed the link, with median precision 0.74 and recall 0.38 for file-level bug classification. — [Microsoft Research replication](https://www.microsoft.com/en-us/research/publication/code-ownership-and-software-quality-a-replication-study/)
- Dissent: a Foucault et al. replication on open source found weaker support. A cross-project study of Windows, Eclipse and Firefox found team size mattered more than ownership in open-source-style processes. — [Microsoft Research page](https://www.microsoft.com/en-us/research/publication/code-ownership-and-software-quality-a-replication-study/) (cites these)
- Parallel change (expand/contract): Fowler describes three phases, expand, migrate and contract, for backward-incompatible changes, so clients move incrementally. Fowler warns that skipping the contract phase leaves the system worse off. Origin date is disputed in secondary sources (2006 Kerievsky vs 2010 talk), so I do not state one. — [Fowler, Parallel Change](https://www.martinfowler.com/bliki/ParallelChange.html); [Thoughtworks Radar](https://www.thoughtworks.com/en-cl/radar/techniques/api-expand-contract)

### Inferences
- Parallel change is the human pattern that most directly fits the interface-overlap failure in section 4: it avoids a single agent changing a signature while others depend on it.
- Ownership-based policies (one agent per file) map to the Bird et al. signal. Whether they reduce defects for agents is untested.

### Gaps
- Trunk-based development, feature flags, branch-by-abstraction, and stacked diffs were not searched. No citations given.
- Awareness tools (e.g., Palantír-style, Sarma et al.) were not searched.
- No LLM-agent study found that tests parallel change or stacked diffs.

## 6. Redundancy and diversity (N-version programming, ensembles)

### Takeaway
Independent versions do not fail independently. Knight and Leveson (1986) found correlated failures in N-version programming, and 2025-2026 studies of LLM ensembles find the same problem. Cross-model ensembles help more than same-model sampling, and plain majority voting can amplify shared errors.

### Cited Findings
- Knight and Leveson (1986, IEEE TSE 12(1):96-109): 27 versions from one specification, tested on one million cases. Independence of failures did not hold statistically. Authors attribute this to shared logical mistakes. Avizienis disputed the findings; Knight and Leveson replied in 1990. — [Leveson reply PDF](https://www.cs.washington.edu/homes/leveson/critics.pdf); [Wikipedia: N-version programming](https://en.wikipedia.org/wiki/N-version_programming) (secondary)
- A 2026 preprint (arXiv 2607.02808) on 224 problems, 12 models, 5 languages and 3 prompting strategies reports that 3- and 5-version ensembles reach only 0.43 and 0.44 of the reliability gain possible under independence. Same-model ensembles fall below 0.3. Prompting strategy had negligible influence. — [arXiv 2607.02808](https://arxiv.org/pdf/2607.02808) (snippet only)
- A "semantic triangulation" paper argues that plurality voting amplifies correlated errors and proposes decorrelating by reformulating the problem. It reports 9% higher reliability than its baseline. Attribution of this paper to the arXiv ID below was unclear in search results, so verify. — [arXiv 2511.12288](https://arxiv.org/html/2511.12288v2)
- EnsLLM (arXiv 2503.15838) votes among LLM programs using CodeBLEU and CrossHair behavioural equivalence, and notes voting helps most when models make complementary errors. — [arXiv 2503.15838](https://arxiv.org/html/2503.15838v2)
- A 2026 arXiv paper on N-version programming with coding agents cites Knight and Leveson and notes the benefit depends on fault independence. Not read in full. — [arXiv 2606.20158](https://arxiv.org/pdf/2606.20158)

### Inferences
- For agent swarms, diversity should come from different models, different specs or behavioural tests, not from sampling one model many times.
- Agents on one model are likely to make correlated errors; this is an inference from the 2026 ensemble result, not a direct test on swarms.

### Gaps
- Avizienis's own papers were not read.
- No study found that measures error correlation among coordinated (not independent) agents.

## Summary of LLM-agent applications

| Mechanism | Applied to LLM coding agents (2023-2026)? | Evidence |
|---|---|---|
| Stigmergy / shared-state traces | Yes, preprint-level | ESEM 2026 PASC; 2611.12412; 2611.00314 |
| Blackboard | Yes, for data and research tasks; not for concurrent code edits | 2510.01285; 2507.01701; 2511.14043 |
| Tuple spaces | Not found | Not searched |
| Contract net | Yes, in other domains; not for code regions | 2608.12371; 2506.01900 |
| Auctions / market allocation | Not found for code | Not searched in depth |
| File/dependency partitioning | Yes | STORM 2605.20563; CoCoder NeurIPS 2026; NP-Bench 2610.07261; Async SWE 2603.21489 |
| Parallel change / stacked diffs | Not found | Fowler (human practice) only |
| Ownership / Conway / congruence | Not found for agents | Human studies only |
| Ensembles and diversity | Yes | 2607.02808; 2503.15838 |

## Overall gaps
- Classical papers not searched: Grassé, ACO, Hearsay-II, BB1, Linda, Parnas, DSM, combinatorial auctions, Elliott, Avizienis.
- Only one search per topic; full texts were not fetched. Reported numbers come from snippets and should be checked before citing.
- Several LLM-agent results (CooperBench, CodeCRDT, CoCoder) are from 2026 preprints or conference posters, not peer-reviewed journal work.
