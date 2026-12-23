---
name: init-repo-autodetect
accept: cargo test --locked -p swarm-queue --lib init:: 2>&1 | grep -q 'test result: ok. [1-9]'
---

Implement zero-token repository onboarding and optional enhancer CLI auto-detection
in a new module `crates/swarm-queue/src/init.rs` and export `pub mod init;` in
`crates/swarm-queue/src/lib.rs` (placed alphabetically between `pub mod hedge;`
and `pub mod inspection;`).

Requirements (std-only Rust 1.87, zero external crates):
1. Define:
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub enum ToolRole { SymbolIndex, Search, TestRunner, AgentRunner }`
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct DetectedTool { pub name: String, pub path: String, pub role: ToolRole }`
   - `#[derive(Clone, Debug, PartialEq, Eq)] pub struct RepoInitPlan { pub ecosystem: String, pub full_test_cmd: Option<String>, pub fast_test_cmd: Option<String>, pub check_cmd: Option<String>, pub detected_runners: Vec<DetectedTool>, pub detected_enhancers: Vec<DetectedTool>, pub starter_commands: Vec<String> }`
2. Implement `pub fn detect_repo_init(repo: &Path) -> RepoInitPlan` and
   `pub fn detect_repo_init_with_env(repo: &Path, path_env: Option<&str>, home_dir: Option<&Path>) -> RepoInitPlan`
   (the latter allows deterministic unit tests without touching the host's real PATH or HOME).
3. Ecosystem & command detection from files at `repo` root (no network, no heavy subprocesses):
   - `Cargo.toml` -> ecosystem `"cargo"`, `check_cmd: Some("cargo check --locked --all-targets -q")`, `full_test_cmd: Some("cargo test --locked --all")` (or `"cargo nextest run --locked --all-targets"` as `fast_test_cmd` if `cargo-nextest` is detected).
   - `pyproject.toml` or `pytest.ini` -> ecosystem `"python"`, `full_test_cmd: Some("pytest")` (prefer `"uv run pytest"` if `uv.lock` exists), `fast_test_cmd: Some("pytest --testmon")` if `pytest-testmon` or `pyproject.toml` mentions `testmon`, `check_cmd: Some("ruff check .")` if `ruff` is detected.
   - `package.json` -> ecosystem `"node"`, detect `turbo` (`turbo.json` + `turbo` CLI) or `nx` (`nx.json` + `nx` CLI) for `fast_test_cmd` (`"npx turbo run test --filter=...[HEAD]"` / `"npx nx affected -t test"`), `full_test_cmd: Some("npm test")`, `check_cmd: Some("npx tsc --noEmit")` if `tsconfig.json` exists.
   - `go.mod` -> ecosystem `"go"`, `full_test_cmd: Some("go test ./...")`, `check_cmd: Some("go vet ./...")`.
   - `Package.swift` -> ecosystem `"swift"`, `full_test_cmd: Some("swift test")`, `check_cmd: Some("swift build")`.
   - `Makefile` fallback -> ecosystem `"make"`, `full_test_cmd: Some("make test")` if `test:` target appears in `Makefile`.
   - Otherwise ecosystem `"unknown"`.
4. Tool detection scanning `path_env` (executable files) plus `home_dir/.claude/local/claude`:
   - `AgentRunner`: `claude`, `codex`.
   - `SymbolIndex`: `ctags`, `sg`, `ast-grep`.
   - `Search`: `rg`.
   - `TestRunner`: `cargo-nextest`, `pytest`, `turbo`, `nx`, `ruff`.
5. Populate `starter_commands` with 2-3 tailored, safe starter commands (e.g., `swarm calibrate . '<full_test_cmd>'`, `swarm goal "<describe concrete goal>" . --execute --no-auto-merge`, `swarm verify .`).
6. Implement `RepoInitPlan::render_summary(&self) -> String` and `RepoInitPlan::to_json(&self) -> String` (using `crate::events::json_escape`).
7. Add thorough unit tests in `crates/swarm-queue/src/init.rs` using temporary directories and fake executable scripts in a custom `path_env` (never touch real `~/.swarm`).

Do not modify or rename any existing tests. Do not run the full test suite;
run `cargo fmt --all`, `sh .swarm/check`, and `sh .swarm/accept` before `sh .swarm/land`.
