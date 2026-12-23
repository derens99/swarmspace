# Concurrency-Control Theory for Many LLM Coding Agents Editing One Codebase

Scope note: findings below come from search-result snippets and abstracts unless marked "fetched" (none were fetched in full). Items marked **[unverified]** are from background knowledge and were not confirmed by a search in this pass. Secondary summaries are labelled as such.

## 1. Optimistic CC, MVCC, snapshot isolation, SSI, write skew

### Takeaway
Kung & Robinson's OCC (read, validate, write phases) and Cahill et al.'s SSI are the two load-bearing results: OCC defers conflict detection to commit, and SSI shows that snapshot isolation's one anomaly class (write skew) can be detected at runtime by tracking rw-antidependencies. The direct analogue for code is "two patches that merge textually but break together," which is exactly the case no read/write-set check on files catches unless the read sets are semantic.

### Cited Findings
- Kung & Robinson, "On Optimistic Methods for Concurrency Control," ACM TODS 6(2), 1981, pp. 213-226, DOI 10.1145/319566.319567. Transactions run in a read phase, a validation phase, and a write phase; serial validation performs validation and write atomically, parallel validation lets them overlap. The paper argues optimistic methods rely on transaction backup as the control mechanism, "hoping" conflicts will not occur. — [Kung 1981 PDF](https://www.eecs.harvard.edu/~htk/publication/1981-tods-kung-robinson.pdf); [BibTeX/summary](https://research.cs.wisc.edu/trans-memory/biblio/bibhtml/kung_occ_tds_1981.html)
- Kung & Robinson's paper includes an analysis that optimistic control is a win for large B-trees because degenerate access patterns are rare. — [summary via search](https://people.eecs.berkeley.edu/~fox/summaries/database/optimistic_concurrency.html) (secondary)
- Cahill, Röhm, Fekete, "Serializable isolation for snapshot databases," SIGMOD 2008 (best paper); journal version ACM TODS 2009. SSI detects and aborts "dangerous" triplets of concurrent transactions to prevent write-skew-type anomalies, for arbitrary applications. Readers do not block writers. — [Wikipedia SI](https://en.wikipedia.org/wiki/Snapshot_isolation); [Fekete 2008 PDF](https://courses.cs.washington.edu/courses/csep544/09sp/resources/fekete-sigmod2008.pdf) (summary cites these claims; full paper not read)
- Fekete, Liarokapis, O'Neil, O'Neil, Shasha, "Making Snapshot Isolation Serializable," ACM TODS 30(2), 2005, pp. 492-528. Gives a theory for when an application under SI is guaranteed serializable, and guidance for modifying it when not. Case study on TPC-C. Write skew: SI allows transactions that update different items appearing in each other's read sets. Fixes: materialize the conflict (a shared conflict-table row both write), or promotion (turn a read into a write). — [Shasha SI talk](https://cs.nyu.edu/~shasha/papers/SItalk.pdf); [paper PDF mirror](https://www-users.cselabs.umn.edu/classes/Spring-2018/csci8980/Papers/ConcurrencyControl/serializable-snapshot.pdf)
- Fekete et al. (2005) show every non-serializable SI execution contains two consecutive vulnerable (rw) edges; SSI tracks exactly these. — [Wikipedia SI](https://en.wikipedia.org/wiki/Snapshot_isolation) (secondary; consistent with the 2005 paper's abstract)
- PostgreSQL implements SERIALIZABLE as SSI since 9.1. SIREAD predicate locks are non-blocking bookkeeping recording reads; they are tuple/page/relation granularity and promoted to coarser grain when the lock table fills (default max_predicate_locks_per_xact = 64). SSI looks for a "dangerous structure" of two adjacent rw-conflict edges and aborts a transaction; applications must retry on serialization failure. Transactions at other isolation levels are not affected. — [PostgreSQL SSI wiki](https://wiki.postgresql.org/wiki/SSI); [Serializable wiki](https://wiki.postgresql.org/wiki/Serializable); [predicate.c comments](https://doxygen.postgresql.org/predicate_8c_source.html) (snippets only; the official manual page was not retrieved, so check postgresql.org/docs for exact wording)
- Before 9.1, PostgreSQL's SERIALIZABLE was actually snapshot isolation. — [PostgreSQL SSI wiki](https://wiki.postgresql.org/wiki/SSI) (snippet)

### Inferences
- Code analogue of write skew: two agents each read a shared symbol set (e.g., an API signature, a config schema, a test fixture), each writes to a disjoint file, both merges are textually clean, and the combined tree fails to compile or violates an invariant. File-level read/write sets miss this because the conflicting "read" is of a semantic dependency (a call graph edge), not of a file both touched.
- SSI-style detection maps onto this: record which symbols each agent read (rw-edges from dependency analysis), and abort or serialize when two concurrent agents form a dangerous structure. The cost is a dependency-graph oracle; the cited papers do not address code.
- Fekete's "materialize the conflict" fix maps to making a hidden shared resource explicit (e.g., a single lockfile or a shared interface-version counter that every change touches), which converts a skew into a direct write-write conflict that ordinary merge/lock logic can see.

### Gaps
- No source found that applies SSI-style dangerous-structure detection to source code or to agents. (The closest is the STORM preprint in section 7, which checks writes against agents' views but does not, per the snippet, use rw-antidependency cycles.)
- Quantitative SSI abort rates versus SI were not retrieved.

---

## 2. Optimistic vs pessimistic under contention; long transactions; starvation/livelock; remedies

### Takeaway
The classic result (Agrawal, Carey, Livny 1987) is that blocking (2PL with deadlock detection) generally beats restart-oriented schemes at medium-to-high resource utilization, and that restart-based control thrashes under contention with long transactions. OCC wins when conflicts are rare and aborts are cheap; the regime flips when transactions are long and the abort cost is high. Starvation and livelock remedies (wound-wait, backoff, priority ageing) are standard but I did not retrieve their primary sources.

### Cited Findings
- Agrawal, Carey, Livny, "Concurrency Control Performance Modeling: Alternatives and Implications," ACM TODS 12(4), Dec 1987, pp. 609-654. Compares blocking, immediate-restart, and optimistic algorithms under a full system model. With infinite resources, blocking thrashes from conflicts; immediate-restart plateaus because its adaptive delay limits parallelism. The paper concludes dynamic 2PL is a better choice than restart-oriented algorithms for systems at medium to high resource utilization. Conclusions depend heavily on the resource model. — [Agrawal 1987 PDF](https://web.eecs.umich.edu/~jag/eecs584/papers/acl.pdf); [summary](https://blog.acolyer.org/2016/01/07/concurrency-control-performance/) (secondary); [Berkeley slides](https://people.eecs.berkeley.edu/~adj/cs262/Lec_10_24.html) (simplified to "blocking beats restarting")
- Shavit & Touitou (PODC 1995) note that many STMs follow locking-with-helping so that stalled transactions do not hold locks forever. — [Shavit-Touitou PDF](https://cs.uwaterloo.ca/~brecht/courses/epfl/Possible-Readings/transactional-memory/software-trans-mem-podc-1995.pdf) (secondary summary via course notes)
- Herlihy, Luchangco, Moir (PODC 2003, DSTM): obstruction-free design is weaker than lock-free but simpler; obstruction-freedom does not rule out livelock because interfering threads can keep aborting each other, so the contention manager is essential. Contention managers are modular and swappable. — [2003 PODC DSTM](https://eecs.wsu.edu/~hauser/teaching/Concurrent-S08/handouts/2003-PODC-DSTM.pdf); [Herlihy et al. DSTM](https://www.cs.auckland.ac.nz/compsci703s1c/resources/DSTM-HerlihyMoirScherer.pdf)
- Scherer & Scott, PODC 2005, studies advanced contention managers for DSTM. — [2005 PODC CM](https://www.cs.rochester.edu/u/scott/papers/2005_PODC_CM.pdf) (cited by title; content not read)
- Wound-wait and wait-die (Rosenkrantz, Stearns, Lewis, ACM TODS 1978) **[unverified]**: a search for this returned no relevant results. From background knowledge: wound-wait lets an older transaction abort (wound) a younger lock holder, and wait-die lets a younger requester abort itself; both use timestamps to guarantee no deadlock and, with timestamp retention on restart, no starvation.

### Inferences
- Long agent "transactions" (a multi-hour refactor) behave like long OLTP transactions: under OCC each abort discards a large amount of work, so the abort-cost term dominates. Short edits (one function) keep OCC cheap.
- The 1987 result implies that for long, contended edits a lock-like scheme (claim a region, block others) can beat restart-on-conflict. The resource model matters: LLM-agent cost is dominated by inference tokens, not CPU, which is a different regime than the one the 1987 paper modelled.
- Timestamp-retained restarts (wound-wait style) are the natural fix for agent starvation: an agent that keeps losing gains priority over time.

### Gaps
- No primary source retrieved for wound-wait/wait-die or for backoff policies; no source retrieved for transaction chopping (Shasha et al.) in this pass.
- No measured abort-cost-versus-contention curve for LLM agents exists in the sources found.

---

## 3. Deterministic databases (Calvin) and pre-declared read/write sets

### Takeaway
Calvin fixes a global order of transactions in a replicated log before execution, so every replica executes identically and no distributed commit protocol or abort-on-conflict is needed. Its price is that each transaction must declare its read and write sets up front (or use a predict-and-verify step for dependent reads). The agent analogue is pre-declared file/symbol claims with a scheduler that orders them; this removes aborts but requires honest, accurate declarations.

### Cited Findings
- Thomson et al., "Calvin: Fast Distributed Transactions for Partitioned Database Systems," SIGMOD 2012. Deterministic ordering via a replicated log; replicas execute in the same order; avoids two-phase commit. Evaluation reported ~500k TPC-C txn/s on a 100-node EC2 cluster (2012 figure). — [Princeton PDF](https://www.cs.princeton.edu/courses/archive/fall19/cos418/papers/calvin.pdf); [CMU copy](https://15799.courses.cs.cmu.edu/fall2013/static/papers/p1-thomson.pdf)
- Calvin requires each transaction to declare read and write sets; transactions whose access sets depend on reads are handled by a run-recording-then-verify ("optimistic lock location prediction") step, re-issuing the transaction if the read set changed. — [Calvin PDF mirror](https://ceres.cs.umd.edu/818/papers/calvin.pdf); [Colyer summary](https://blog.acolyer.org/2019/03/29/calvin-fast-distributed-transactions-for-partitioned-database-systems/) (secondary)
- Journal version: Thomson et al., "Fast Distributed Transactions and Strongly Consistent Replication for OLTP Database Systems," ACM TODS 39(2), 2014, article 11. — [citation listing](https://www.academia.edu/124104230/Fast_Distributed_Transactions_and_Strongly_Consistent_Replication_for_OLTP_Database_Systems) (metadata only)
- Bailis et al., "Coordination Avoidance in Database Systems," PVLDB 8(3), 2014 (presented VLDB 2015). Introduces invariant confluence: operations whose merge preserves every invariant can run without coordination. Reports a prototype reaching ~12.7M TPC-C New-Order/s on 200 servers. — [UCSB PDF](https://sites.cs.ucsb.edu/~rich/class/cs293b-cloud/papers/bailis-avoidance.pdf); [summary](https://www.alphaxiv.org/abs/1402.2237.md) (secondary for the throughput figure)

### Inferences
- Pre-declaration is cheap for agents if the claim is coarse: "I will touch module X" is a lock; "I will touch symbols S" is a finer declaration. Calvin's scheduler then sequences conflicting claims and lets non-conflicting ones run in parallel, with zero aborts. The cost is false conflicts from over-declaration and blocking from under-declaration (which Calvin turns into a restart).
- Dependent-read problem is the agent problem: an agent often does not know which files it will touch until it has read the code. Calvin's trick (dry-run, record, verify, re-run) maps to: plan read-only, record the touched set, re-validate the set at commit.

### Gaps
- No source found applying Calvin-style ordering to coding agents. Searches were not run specifically for this, so absence is not proven.
- Calvin's throughput numbers are for OLTP key-value workloads; no transfer evidence to code editing.

---

## 4. Software transactional memory: retry, nesting, composability, contention managers

### Takeaway
STM's main lessons are that retry is cheap only when conflicts are rare, that composability is the real selling point (not speed), and that contention management is a separable policy problem. Obstruction-free STMs livelock without a manager, so contention management is not optional.

### Cited Findings
- Shavit & Touitou, "Software Transactional Memory," PODC 1995, pp. 204-213 (journal version Distributed Computing 1997). Software-only STM for static transactions (known access sets), non-blocking, helping-based so stalled transactions' locks are released. — [BibTeX/summary](https://research.cs.wisc.edu/trans-memory/biblio/bibhtml/shavit_software-transactional-memory_podc_1995.html); [PDF](https://cs.uwaterloo.ca/~brecht/courses/epfl/Possible-Readings/transactional-memory/software-trans-mem-podc-1995.pdf)
- Herlihy, Luchangco, Moir, DSTM (PODC 2003): dynamic, obstruction-free; contention managers pluggable without changing transaction code. — [PODC 2003 PDF](https://eecs.wsu.edu/~hauser/teaching/Concurrent-S08/handouts/2003-PODC-DSTM.pdf)
- Herlihy and Moss's hardware transactional memory is the origin the Shavit-Touitou paper builds on. — [Shavit-Touitou abstract context](https://dx.doi.org/10.1145/224964.224987) (metadata)
- Patents describe contention management as separable from the obstruction-free implementation. — [Moir/Luchangco/Herlihy patent](https://patents.justia.com/patent/20060173885) (patent text; not a peer-reviewed claim)

### Inferences
- Retry cost in STM is re-executing the transaction body. For agents this is re-running an LLM call; the lesson is that agents should commit small, so retries are cheap, and retries should be driven by a contention manager, not immediate re-execution (which livelocks).
- The composability lesson suggests agents should expose "transactions" as composable units (a change set that can be nested inside a larger plan), with rollback to a savepoint rather than to the start.

### Gaps
- STM papers were not read in full; claims about retry cost are inferred, not measured for LLM agents.
- Nested-transaction semantics (closed vs open nesting) were not verified in this pass.

---

## 5. Commutativity: escrow, CRDTs, coordination avoidance, invariant confluence, CALM

### Takeaway
Operations commute or are monotone on a codebase more often than naively assumed: adding a new file, adding a new entry to a registry or a set, and adding new test cases are monotone (no invariant broken by merging). Modifying or deleting shared state, renaming symbols, and changing a shared interface are non-monotone and need coordination. CALM and invariant confluence formalise this boundary; neither has been applied to code in a source I found.

### Cited Findings
- Bailis et al. (VLDB 2014): invariant confluence is the test; if an operation's merge preserves all invariants, no coordination is needed; the paper reports that many common integrity constraints and operations in real applications are invariant-confluent. — [UCSB PDF](https://sites.cs.ucsb.edu/~rich/class/cs293b-cloud/papers/bailis-avoidance.pdf); [arXiv abstract](https://arxiv.org/abs/1402.2237v1)
- CALM ("Consistency As Logical Monotonicity"): Hellerstein & Alvaro, "Keeping CALM: When Distributed Consistency is Easy" (CACM 2020, arXiv 1901.01930). Programs with consistent coordination-free implementations are those expressible in monotonic logic. Ameloot, Neven, Van den Bussche supplied the formalisation; the conjecture was presented at PODS 2010. — [arXiv 1901.01930](https://arxiv.org/abs/1901.01930v2); [Berkeley overview](https://rise.cs.berkeley.edu/blog/an-overview-of-the-calm-theorem/)
- A 2025 preprint gives a two-directional version (monotone ⇔ coordination-free). — [arXiv 2504.01141](https://arxiv.org/pdf/2504.01141) (not read in full)
- A 2026 preprint "Complete CALM" by Hellerstein generalises beyond relational transducers. — [arXiv 2602.09435](https://arxiv.org/html/2602.09435v3) (abstract only; not read)
- Escrow transactions (O'Neil 1986) and the broader CRDT literature were **not** retrieved in this pass. Escrow is cited here from background knowledge **[unverified]**: it reserves a bounded quantity so that decrements commute within the reserve.

### Inferences (codebase commutativity table; my judgement, not sourced)
- Monotone / coordination-free-leaning: adding a new file; adding a new test; appending to an unordered set (e.g., a dependency list, a feature flag set); adding a new enum case if all consumers are non-exhaustive.
- Non-monotone / needs coordination: renaming or deleting a symbol; changing a function signature; editing a shared config value; reordering an ordered registry (e.g., route order, migration order); any change whose validity depends on the absence of another change (e.g., "exactly one default").
- Escrow analogue: a fixed-size budget (a single port number, a unique migration version number) can be pre-allocated per agent, making allocations commute within the reserve.

### Gaps
- No source found applying invariant confluence to a codebase. The commutativity table above is my inference and should be checked by the report writer as unsourced.

---

## 6. CRDTs and operational transformation for text, trees, ASTs; what breaks for source code

### Takeaway
CRDTs give convergence for text, but convergence is not correctness: the best-cited case study (CodeCRDT) reports zero merge failures but 5-10% semantic conflicts. Tree-structured moves are solvable as CRDTs (Kleppmann et al. 2021) but needed careful design to avoid cycles. Source code's problems are semantic (type-checks, invariants) rather than syntactic, and no CRDT resolves those.

### Cited Findings
- Kleppmann, "Moving Elements in List CRDTs," PaPoC 2020 (DOI 10.1145/3380787.3393677): adds an explicit move operation to list CRDTs; moving ranges of elements is left as open. — [PaPoC 2020 PDF](https://www.cl.cam.ac.uk/research/dtg/www/files/publications/public/mk428/list-move-papoc20.pdf)
- Kleppmann, Mulligan, Gomes, Beresford, "A highly-available move operation for replicated trees," IEEE TPDS 33(7), Oct 2021, pp. 1711-1724. Concurrent subtree moves in replicated trees; the algorithm prevents cycles and converges. The authors report bugs in Google Drive and Dropbox with concurrent moves. — [Kleppmann 2021 post](https://kleppmann.com/2021/10/07/crdt-tree-move-operation.html) (secondary summary of the paper)
- CodeCRDT (Pugachev, arXiv 2510.18893, 18 Oct 2025): agents coordinate by observing a shared CRDT-backed state; reports 100% convergence and zero merge failures across 600 trials, speedup up to 21.1% on some tasks and slowdown up to 39.4% on others, and 5-10% semantic conflicts that convergence does not prevent. Arxiv record is v1 only; the HTML lists "Anonymous Authors" while arXiv lists an author, an inconsistency to note. — [arXiv abstract](https://arxiv.org/abs/2510.18893?context=cs); [HTML](https://arxiv.org/html/2510.18893v1)
- Ink & Switch: Upwelling (2023) and Patchwork (2024-2026) are version-control research for writers and creators, built on Automerge; Patchwork explores branching, auto-saved granular history, and diffing for non-prose media. Backstitch (2025) targets game development. — [Ink & Switch 2024 notebook](https://www.inkandswitch.com/patchwork/notebook/2024-version-control/); [Upwelling summary by Kleppmann](https://martin.kleppmann.com/2023/03/09/upwelling-version-control-for-writers.html); [Litt write-up](https://buttondown.com/geoffreylitt/archive/towards-universal-version-control-with-patchwork)
- Yjs and Automerge internals were not retrieved in this pass; no claims about them are made here.

### Inferences
- What breaks for source code: (a) CRDT merge is syntax-blind, so two convergent edits can produce a non-parsing file (the 5-10% class in CodeCRDT is likely this and semantic breakage); (b) renames and moves interact with references in other files, which a per-file or per-tree CRDT does not track; (c) line-based text CRDTs lose intent when two agents edit the same function.
- Tree-CRDT moves (Kleppmann 2021) fit directory-structure moves, not AST edits: moving a file is solvable; moving a function between files while it is called elsewhere is not solved by the move CRDT alone.
- Version control as CRDT (Pijul-style patch theory, Ink & Switch's approach) gives commutative patches, but patch commutation still needs a semantic check for the skew case in section 1.

### Gaps
- No source found that evaluates a CRDT or OT scheme on real codebases at scale; CodeCRDT's 600-trial evaluation is the only agent-specific data found, and it is a single preprint.
- Pijul / patch-theory papers were not searched in this pass.

---

## 7. Explicit application to AI coding agents or version control (2023-2026)

### Takeaway
Several 2025-2026 preprints apply these ideas to concurrent AI coding agents. They are recent arXiv preprints, mostly not peer reviewed, and their numbers should be treated as unverified until the papers are read. The field is active enough that the report writer should cite them as early evidence, not settled results.

### Cited Findings
- CodeCRDT (arXiv 2510.18893): CRDT-based lock-free concurrent generation, with the convergence and semantic-conflict results above. — [arXiv](https://arxiv.org/abs/2510.18893?context=cs)
- STORM (arXiv 2605.20563): argues git-worktree isolation defers conflicts to a costly merge step and proposes checking writes against each agent's view at write time. — [arXiv 2605.20563](https://arxiv.org/pdf/2605.20563.pdf) (snippet only; not read)
- CAID / branch-and-merge (arXiv 2603.21489): reports branch-and-merge as a central coordination mechanism for multi-agent software engineering with consistent gains on Commit0 and PaperBench. — [arXiv 2603.21489](https://arxiv.org/html/2603.21489v1) (snippet only)
- ESEM 2026, "Coordinating agents on a shared Git workspace": peer awareness reduced destructive concurrent edits by about 47% and cost per resolved task by about 20%; authors call some findings preliminary. — [Dagstuhl LIPIcs PDF](https://drops.dagstuhl.de/storage/00lipics/lipics-vol394-esem2026/LIPIcs.ESEM.2026.18/LIPIcs.ESEM.2026.18.pdf) (snippet only)
- AgenticFlict (arXiv 2604.03551): dataset of textual merge conflicts in AI-agent pull requests on GitHub. — [arXiv 2604.03551](https://arxiv.org/pdf/2604.03551) (snippet only)
- NP-Bench (arXiv 2610.07261): evaluates parallel coding agents on clean-merge success, wasted work, and scope compliance; includes a scheduling planner. — [arXiv 2610.07261](https://arxiv.org/pdf/2610.07261) (snippet only)
- "Asymmetric Repository Lineage Modeling and Verifier-Guided Coordination in Concurrent AI Coding Agents" (arXiv 2610.04779) and "ATM: CID-Brokered Pre-Write Admission for Multi-Agent Code Co-Synthesis" (arXiv 2607.00041): titles only in search results; not read.
- A July 2026 study (arXiv 2607.04697) measures how often AI coding agents submit PRs to the same repository concurrently. — [arXiv 2607.04697](https://arxiv.org/abs/2607.04697) (snippet only)

### Inferences
- Several of these (STORM, ATM, CodeCRDT) are direct analogues of the write-time admission idea that SSI and Calvin suggest: detect the conflict before write (SSI-style) or sequence declared claims before execution (Calvin-style). NP-Bench and AgenticFlict provide empirical baselines to compare against.
- None of the snippets say they use rw-antidependency or invariant-confluence reasoning; the report writer should check whether any does.

### Gaps
- Full papers were not read; all results above rest on search snippets and must be verified before citing numbers.
- No source found that applies SSI dangerous-structure detection, Calvin determinism, or invariant confluence to code by name. Absence is based on a limited search pass (about 15 queries total in this effort).

---

## Summary of what was not verified
- Wound-wait/wait-die primary source (Rosenkrantz et al. 1978): not retrieved.
- Transaction chopping (Shasha et al.), escrow (O'Neil 1986), Yjs/Automerge internals, Pijul/patch theory, and nested STM semantics: not retrieved.
- PostgreSQL official manual wording: not retrieved; statements above come from the community wiki and source comments.
- All 2025-2026 agent papers: snippet-level only.
