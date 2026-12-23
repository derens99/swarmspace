---
name: context-pack-repomap
accept: cargo test --locked -p swarm-queue --lib context_pack:: 2>&1 | grep -q 'test result: ok. [1-9]'
---

Implement a zero-token RepoMap-style surgical context pack builder in a new module
`crates/swarm-queue/src/context_pack.rs` and export `pub mod context_pack;` in
`crates/swarm-queue/src/lib.rs` (placed alphabetically between `pub mod config;`
and `pub mod contract;`).

Requirements (std-only Rust 1.87, zero external crates):
1. Define:
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct ContextPackOptions { pub max_files: usize, pub max_symbols_per_file: usize, pub max_bytes: usize, pub use_external_ctags: bool }` with `Default` (`max_files: 8`, `max_symbols_per_file: 12`, `max_bytes: 6144`, `use_external_ctags: true`).
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct ContextFileBrief { pub path: String, pub role: String, pub symbols: Vec<String>, pub score_milli: u32 }`
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct ContextPack { pub target_files: Vec<String>, pub related_files: Vec<ContextFileBrief>, pub cochange_neighbors: Vec<(String, u32)>, pub suggested_test_cmd: Option<String>, pub truncated: bool }`
2. Implement `pub fn build_context_pack(repo: &Path, target_files: &[String], base_test_cmd: Option<&str>, memory_dir: Option<&Path>, opts: &ContextPackOptions) -> ContextPack`.
3. Symbol extraction:
   - When `opts.use_external_ctags` is true and `ctags` is available and supports `--output-format=json`, optionally invoke it on the bounded candidate file list (ignoring errors cleanly).
   - Always have a fast, deterministic pure-Rust fallback (and test it directly with `use_external_ctags: false`) that reads files safely (capped at 512 KiB per file, rejecting `..` or absolute paths) and extracts top-level symbol signatures using `crate::intent::defined_name` (and trimming body after `{` or `:` for compact one-line signatures).
4. Neighbor discovery & PageRank-like relevance ranking:
   - List tracked source files via `crate::process::git_command` (`git ls-files`) capped safely (e.g., 400 candidate source files, prioritizing same directory / sibling modules first).
   - Build a lightweight symbol-reference graph between `target_files` and candidate files (checking if symbols defined in file A are mentioned in file B or vice versa).
   - Run a small deterministic iterative PageRank pass (e.g., 8 iterations, teleport probability back to `target_files`) to rank the top `opts.max_files` related files by `score_milli` (tie-breaking alphabetically by path).
   - Query `crate::cochange::CoChangeGraph::from_repo(repo, ...)` when available to collect top co-change neighbors for `target_files` (as `(path, confidence_pct)`).
   - When `base_test_cmd` is provided, call `crate::affected::select_affected_test_cmd_with_memory` to populate `suggested_test_cmd` if narrowed (or keep base command with learned tests noted).
5. Implement `ContextPack::render_prompt_block(&self, max_bytes: usize) -> String`:
   - Renders a compact Markdown section (`## Repo context pack (auto-generated)`) listing target symbols, ranked related files + key signatures, co-change cautions, and `suggested_test_cmd`.
   - Strictly caps output at `max_bytes` (setting/respecting truncation cleanly on UTF-8 char boundaries). Returns an empty string if there is nothing useful to show.
6. Add thorough unit tests in `crates/swarm-queue/src/context_pack.rs` (creating temp git repos with `git_command`) verifying pure-Rust symbol extraction, PageRank neighbor ranking, co-change neighbor surfacing, `max_bytes` truncation, and empty-target behavior.

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
