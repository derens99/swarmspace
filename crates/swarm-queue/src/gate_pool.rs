//! Baseline-seeded MVCC CoW checkpoints, the disjoint gate pool and TicToc cones.

use std::collections::{BTreeSet, VecDeque};
use std::io;
use std::path::{Component, Path, PathBuf};

use swarm_coord::{ConeLedger, ConflictReason, DepCone, LinearizeVerdict};
use swarm_syntax::{is_common_keyword, is_ident_continue, is_ident_start, take_ident};
use swarm_workspace::{rebase_cargo_paths, CheckpointStore, RebaseStats};

use crate::intent::{compute_blast_radius, defined_name, is_source, parse_diff_git_b_path};
use crate::process::{checked, git_command};

/// Manages baseline-seeded immutable MVCC copy-on-write checkpoints backed by
/// [`CheckpointStore`], automatically refreshing on accepted landings, pruning
/// stale checkpoints to bound disk usage, and rebasing Cargo metadata paths
/// when seeding new worker or gate checkouts.
#[derive(Debug, Clone)]
pub struct WarmCheckpointManager {
    store: CheckpointStore,
    refresh_every: usize,
    max_retained: usize,
    landings_since_publish: usize,
    latest_tip: Option<String>,
    retained_tips: VecDeque<String>,
}

impl WarmCheckpointManager {
    /// Create a checkpoint manager under `<run_dir>/build_snapshots` with
    /// automatic APFS/copy strategy detection and a landing refresh cadence.
    ///
    /// `refresh_every` defaults to at least `1` (publish on baseline and every
    /// `refresh_every` accepted landings thereafter).
    pub fn new(run_dir: &Path, refresh_every: usize) -> Self {
        let store = CheckpointStore::auto(run_dir.join("build_snapshots"));
        Self::with_store(store, refresh_every)
    }

    /// Create a checkpoint manager wrapping an explicit [`CheckpointStore`].
    pub fn with_store(store: CheckpointStore, refresh_every: usize) -> Self {
        Self {
            store,
            refresh_every: refresh_every.max(1),
            max_retained: 1,
            landings_since_publish: 0,
            latest_tip: None,
            retained_tips: VecDeque::new(),
        }
    }

    /// Access the underlying [`CheckpointStore`].
    pub fn store(&self) -> &CheckpointStore {
        &self.store
    }

    /// Configured refresh cadence in accepted landings.
    pub fn refresh_every(&self) -> usize {
        self.refresh_every
    }

    /// Most recently published tip SHA, if baseline has been published.
    pub fn latest_tip(&self) -> Option<&str> {
        self.latest_tip.as_deref()
    }

    /// Number of accepted landings observed since the last published checkpoint.
    pub fn landings_since_publish(&self) -> usize {
        self.landings_since_publish
    }

    /// Returns `true` if a checkpoint for `tip_sha` is currently published.
    pub fn has_checkpoint(&self, tip_sha: &str) -> io::Result<bool> {
        let path = self.store.checkpoint_path(tip_sha)?;
        Ok(path.is_dir())
    }

    /// Publish an immutable MVCC checkpoint for `tip_sha` from a passing
    /// `warm_integration_dir`.
    ///
    /// Always publishes on the initial baseline call (`latest_tip` is `None`).
    /// On subsequent accepted landings, publishes every `refresh_every` calls
    /// and prunes older checkpoints beyond `max_retained` via
    /// [`CheckpointStore::prune_except`]. Never call this for failed gates.
    pub fn publish_tip(
        &mut self,
        tip_sha: &str,
        warm_integration_dir: &Path,
    ) -> io::Result<PathBuf> {
        if let Some(current_tip) = &self.latest_tip {
            if current_tip == tip_sha {
                return self.store.checkpoint_path(tip_sha);
            }
            self.landings_since_publish = self.landings_since_publish.saturating_add(1);
            if self.landings_since_publish < self.refresh_every {
                return self.store.checkpoint_path(current_tip);
            }
        }
        self.force_publish_tip(tip_sha, warm_integration_dir)
    }

    /// Unconditionally publish an immutable MVCC checkpoint for `tip_sha`,
    /// resetting the refresh counter and pruning older checkpoints.
    pub fn force_publish_tip(
        &mut self,
        tip_sha: &str,
        warm_integration_dir: &Path,
    ) -> io::Result<PathBuf> {
        let published = self
            .store
            .publish_checkpoint(tip_sha, warm_integration_dir)?;
        self.landings_since_publish = 0;
        self.latest_tip = Some(tip_sha.to_owned());

        if let Some(pos) = self.retained_tips.iter().position(|t| t == tip_sha) {
            self.retained_tips.remove(pos);
        }
        self.retained_tips.push_back(tip_sha.to_owned());
        while self.retained_tips.len() > self.max_retained {
            self.retained_tips.pop_front();
        }

        let keep: Vec<&str> = self.retained_tips.iter().map(String::as_str).collect();
        self.store.prune_except(&keep)?;
        Ok(published)
    }

    /// Clone the MVCC checkpoint for `tip_sha` into `dst` in O(1) via APFS CoW
    /// (or mtime-preserving copy), then rebase Cargo `.fingerprint`/`.d` path
    /// prefixes from `source_checkout_root` to `dst` if `dst/target` exists.
    pub fn seed_checkout(
        &self,
        tip_sha: &str,
        source_checkout_root: &Path,
        dst: &Path,
    ) -> io::Result<RebaseStats> {
        self.store.clone_checkout(tip_sha, dst)?;
        let target_dir = dst.join("target");
        if !target_dir.is_dir() {
            return Ok(RebaseStats::default());
        }

        let mut stats = rebase_cargo_paths(source_checkout_root, dst, &target_dir)?;

        // Handle symlinked roots (e.g., macOS `/var` -> `/private/var`) when Cargo
        // recorded canonical paths rather than the raw path string.
        if stats.files_rewritten == 0 {
            if let (Ok(canon_src), Ok(canon_dst)) =
                (source_checkout_root.canonicalize(), dst.canonicalize())
            {
                if canon_src != source_checkout_root || canon_dst != dst {
                    let canon_stats = rebase_cargo_paths(&canon_src, &canon_dst, &target_dir)?;
                    stats.files_scanned = stats.files_scanned.max(canon_stats.files_scanned);
                    stats.files_rewritten += canon_stats.files_rewritten;
                    stats.bytes_replaced += canon_stats.bytes_replaced;
                }
            }
        }
        Ok(stats)
    }

    /// Remove a failed or completed checkout without affecting any stored
    /// immutable checkpoints.
    pub fn discard_checkout(path: &Path) -> io::Result<()> {
        CheckpointStore::discard_checkout(path)
    }
}

/// Perform an in-memory three-way merge using `git merge-tree --write-tree`
/// without mutating any working tree or index lock.
///
/// Returns `Ok(Some(tree_oid))` on a clean merge, `Ok(None)` on merge conflict,
/// and `Err` on unexpected Git errors.
pub fn in_memory_merge_tree(
    git_dir: &Path,
    base: &str,
    tip: &str,
    commit: &str,
) -> io::Result<Option<String>> {
    let output = git_command(git_dir)
        .args([
            "merge-tree",
            "--write-tree",
            &format!("--merge-base={base}"),
            tip,
            commit,
        ])
        .output()?;

    match output.status.code() {
        Some(0) => {
            let stdout = String::from_utf8(output.stdout).map_err(io::Error::other)?;
            let tree_oid = stdout
                .lines()
                .next()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| io::Error::other("git merge-tree produced empty tree oid"))?;
            Ok(Some(tree_oid.to_owned()))
        }
        Some(1) => Ok(None),
        _ => Err(io::Error::other(format!(
            "git merge-tree failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ))),
    }
}

/// Minimum directional co-change confidence `P(neighbor | write_path)` added to
/// `DepCone.read_paths` by [`extract_dep_cone_with_cochange`].
const GATE_COCHANGE_MIN_CONF: f64 = 0.35;
/// Maximum co-change neighbors expanded per written file into `DepCone.read_paths`.
const GATE_COCHANGE_TOP_K: usize = 8;

/// Extract a TicToc [`DepCone`] from `base..commit` in `repo`:
/// - `write_paths`: files modified, added, or deleted in `base..commit`
/// - `write_symbols`: symbols defined, mutated, or removed via [`compute_blast_radius`]
/// - `read_paths`: imported/referenced sibling module paths parsed from the diff
///   and changed source files at `commit`, plus `write_paths`
/// - `read_symbols`: symbol identifiers referenced in changed hunks
pub fn extract_dep_cone(repo: &Path, base: &str, commit: &str) -> io::Result<DepCone> {
    extract_dep_cone_with_cochange(repo, base, commit, None)
}

/// Extract a TicToc [`DepCone`] from `base..commit` in `repo`, optionally
/// enriching `read_paths` with high-confidence git co-change neighbors of
/// `write_paths`.
///
/// Inserting strongly coupled neighbors (`min_conf = 0.35`, `top_k = 8`) into
/// `read_paths` (excluding paths already in `write_paths`) preserves read-read
/// parallelism in [`ConeLedger::can_linearize`] while automatically serializing
/// concurrent writers to historically coupled files in languages with no static
/// import parser (such as Swift/Xcode).
pub fn extract_dep_cone_with_cochange(
    repo: &Path,
    base: &str,
    commit: &str,
    cochange: Option<&crate::cochange::CoChangeGraph>,
) -> io::Result<DepCone> {
    let name_output = checked(
        git_command(repo).args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "--no-renames",
            base,
            commit,
        ]),
        "list changed files for dep cone",
    )?;
    let changed_files: Vec<String> = String::from_utf8_lossy(&name_output.stdout)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();

    let diff_output = checked(
        git_command(repo).args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--unified=3",
            "--no-renames",
            base,
            commit,
        ]),
        "compute diff for dep cone",
    )?;
    let diff = String::from_utf8_lossy(&diff_output.stdout);

    let mut cone = extract_dep_cone_from_diff(&diff, Some(repo));
    for file in &changed_files {
        let norm = normalize_rel_path(file);
        if !norm.is_empty() {
            cone.write_paths.insert(PathBuf::from(&norm));
            cone.read_paths.insert(PathBuf::from(&norm));
        }
        if is_source(file) {
            if let Ok(blob) = git_show_file(repo, commit, file) {
                extract_imports_from_source(file, &blob, Some(repo), &mut cone.read_paths);
            }
        }
    }

    if let Some(graph) = cochange {
        expand_cone_with_cochange(&mut cone, graph);
    }

    Ok(cone)
}

fn expand_cone_with_cochange(cone: &mut DepCone, cochange: &crate::cochange::CoChangeGraph) {
    let write_paths: Vec<PathBuf> = cone.write_paths.iter().cloned().collect();
    for write_path in &write_paths {
        let Some(path_str) = write_path.to_str() else {
            continue;
        };
        for neighbor in cochange.neighbors(path_str, GATE_COCHANGE_MIN_CONF, GATE_COCHANGE_TOP_K) {
            let norm = normalize_rel_path(&neighbor.path);
            if norm.is_empty() {
                continue;
            }
            let neighbor_path = PathBuf::from(norm);
            if !cone.write_paths.contains(&neighbor_path) {
                cone.read_paths.insert(neighbor_path);
            }
        }
    }
}

/// Largest source file in a checkout scanned for imports. A larger one is
/// skipped: its imports still come from the diff hunks and the commit object.
const MAX_DEP_SCAN_BYTES: u64 = 1 << 20;

/// Extract a TicToc [`DepCone`] directly from unified diff text (with optional
/// `repo_root` to resolve sibling module paths on disk).
pub fn extract_dep_cone_from_diff(diff: &str, repo_root: Option<&Path>) -> DepCone {
    let blast = compute_blast_radius(diff);
    let mut cone = DepCone::new();

    for file in &blast.files_touched {
        let norm = normalize_rel_path(file);
        if !norm.is_empty() {
            cone.write_paths.insert(PathBuf::from(&norm));
            cone.read_paths.insert(PathBuf::from(&norm));
        }
    }

    for m in &blast.signature_mutations {
        cone.write_symbols.insert(m.symbol.clone());
    }
    for r in &blast.return_type_changes {
        cone.write_symbols.insert(r.symbol.clone());
    }
    for s in &blast.removed_symbols {
        cone.write_symbols.insert(s.clone());
    }
    for s in &blast.added_symbols {
        cone.write_symbols.insert(s.clone());
    }

    let mut current_file: Option<String> = None;
    let mut current_source = false;
    let mut in_hunk = false;

    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            if let Some(path) = parse_diff_git_b_path(line) {
                current_source = is_source(path);
                current_file = Some(path.to_owned());
            } else {
                current_source = false;
                current_file = None;
            }
            in_hunk = false;
            continue;
        }
        if line.starts_with("@@") {
            in_hunk = true;
            continue;
        }
        if !(current_source && in_hunk) {
            continue;
        }
        let Some(file) = current_file.as_deref() else {
            continue;
        };

        let body = if let Some(rest) = line.strip_prefix('+') {
            if line.starts_with("+++") {
                continue;
            }
            rest
        } else if let Some(rest) = line.strip_prefix('-') {
            if line.starts_with("---") {
                continue;
            }
            rest
        } else if let Some(rest) = line.strip_prefix(' ') {
            rest
        } else {
            continue;
        };

        extract_imports_from_line(file, body, repo_root, &mut cone.read_paths);
        extract_referenced_symbols(body, &cone.write_symbols, &mut cone.read_symbols);
    }

    // Also scan full source files on disk when `repo_root` is provided so file-top
    // imports outside diff hunk context are captured. The root can be a
    // worker's own checkout: read a regular file inside it only, never the
    // target of a symlink or a FIFO, and never more than the bound.
    if let Some(root) = repo_root {
        if let Ok(tree) = crate::worker_git::open_tree(root) {
            for file in &blast.files_touched {
                if !is_source(file) {
                    continue;
                }
                let Ok(bytes) = tree.read(file, MAX_DEP_SCAN_BYTES) else {
                    continue;
                };
                if let Ok(content) = String::from_utf8(bytes) {
                    extract_imports_from_source(file, &content, Some(root), &mut cone.read_paths);
                }
            }
        }
    }

    cone
}

fn git_show_file(repo: &Path, commit: &str, path: &str) -> io::Result<String> {
    let spec = format!("{commit}:{path}");
    let out = git_command(repo).args(["show", &spec]).output()?;
    if !out.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("blob not found: {spec}"),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn extract_imports_from_source(
    file: &str,
    content: &str,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    for line in content.lines() {
        extract_imports_from_line(file, line, repo_root, read_paths);
    }
}

fn extract_imports_from_line(
    file: &str,
    raw_line: &str,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    let line = raw_line.trim();
    if line.is_empty() || line.starts_with("//") || line.starts_with('#') || line.starts_with("/*")
    {
        return;
    }

    let ext = Path::new(file)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");

    match ext {
        "rs" => parse_rust_imports(file, line, repo_root, read_paths),
        "py" => parse_python_imports(file, line, repo_root, read_paths),
        "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" => {
            parse_js_ts_imports(file, line, repo_root, read_paths)
        }
        _ => {}
    }
}

fn parse_rust_imports(
    file: &str,
    line: &str,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    let trimmed = strip_rust_vis(line);
    let file_dir = Path::new(file).parent().unwrap_or(Path::new(""));
    let src_root = rust_src_root(file);

    // `mod foo;`
    if let Some(rest) = trimmed.strip_prefix("mod ") {
        let ident = take_ident(rest.trim_start());
        if !ident.is_empty() && rest.contains(';') {
            let base_dir = match Path::new(file).file_name().and_then(|n| n.to_str()) {
                Some("lib.rs" | "main.rs" | "mod.rs") => file_dir.to_path_buf(),
                _ => {
                    let stem = Path::new(file)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("");
                    let nested = file_dir.join(stem);
                    if repo_root.is_some_and(|r| r.join(&nested).is_dir()) {
                        nested
                    } else {
                        file_dir.to_path_buf()
                    }
                }
            };
            push_rust_module_path(&base_dir, ident, repo_root, read_paths);
        }
        return;
    }

    // `use crate::...;` / `use super::...;` / `use self::...;`
    let Some(use_rest) = trimmed.strip_prefix("use ") else {
        return;
    };
    let use_body = use_rest.split(';').next().unwrap_or(use_rest).trim();

    if let Some(after) = use_body.strip_prefix("crate::") {
        resolve_rust_use_tree(&src_root, after, repo_root, read_paths);
    } else if let Some(after) = use_body.strip_prefix("super::") {
        let mut base = file_dir.to_path_buf();
        let file_name = Path::new(file).file_name().and_then(|n| n.to_str());
        if matches!(file_name, Some("mod.rs")) {
            if let Some(parent) = base.parent() {
                base = parent.to_path_buf();
            }
        }
        let mut rem = after;
        while let Some(next) = rem.strip_prefix("super::") {
            if let Some(parent) = base.parent() {
                base = parent.to_path_buf();
            }
            rem = next;
        }
        resolve_rust_use_tree(&base, rem, repo_root, read_paths);
    } else if let Some(after) = use_body.strip_prefix("self::") {
        resolve_rust_use_tree(file_dir, after, repo_root, read_paths);
    }
}

fn strip_rust_vis(line: &str) -> &str {
    let mut rest = line.trim_start();
    if let Some(after) = rest.strip_prefix("pub(") {
        if let Some((_, tail)) = after.split_once(')') {
            rest = tail.trim_start();
        }
    } else if let Some(after) = rest.strip_prefix("pub ") {
        rest = after.trim_start();
    }
    rest
}

fn rust_src_root(file: &str) -> PathBuf {
    let path = Path::new(file);
    let mut acc = PathBuf::new();
    for comp in path.components() {
        acc.push(comp);
        if comp.as_os_str() == "src" {
            return acc;
        }
    }
    path.parent().unwrap_or(Path::new("")).to_path_buf()
}

fn resolve_rust_use_tree(
    base_dir: &Path,
    tree: &str,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    let tree = tree.trim();
    if let Some(inner) = tree.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
        for item in inner.split(',') {
            let seg = take_ident(item.trim());
            if !seg.is_empty() && seg != "self" && seg != "super" {
                push_rust_module_path(base_dir, seg, repo_root, read_paths);
            }
        }
        return;
    }

    let first = take_ident(tree);
    if first.is_empty() || first == "self" || first == "super" {
        return;
    }
    push_rust_module_path(base_dir, first, repo_root, read_paths);

    // Check for nested submodule `first::second::...`.
    if let Some(after_first) = tree.strip_prefix(first).and_then(|s| s.strip_prefix("::")) {
        let second = take_ident(after_first);
        if !second.is_empty() && second.chars().next().is_some_and(char::is_lowercase) {
            let nested_dir = base_dir.join(first);
            let nested_file = nested_dir.join(format!("{second}.rs"));
            let nested_mod = nested_dir.join(second).join("mod.rs");
            if let Some(root) = repo_root {
                if root.join(&nested_file).is_file() {
                    read_paths.insert(PathBuf::from(normalize_rel_path(
                        &nested_file.to_string_lossy(),
                    )));
                } else if root.join(&nested_mod).is_file() {
                    read_paths.insert(PathBuf::from(normalize_rel_path(
                        &nested_mod.to_string_lossy(),
                    )));
                }
            }
        }
    }
}

fn push_rust_module_path(
    base_dir: &Path,
    module: &str,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    // Only lowercase identifiers correspond to Rust modules (skip PascalCase types
    // imported directly from `crate::MyType`).
    if !module.chars().next().is_some_and(char::is_lowercase) {
        return;
    }
    let file_candidate = base_dir.join(format!("{module}.rs"));
    let mod_candidate = base_dir.join(module).join("mod.rs");

    if let Some(root) = repo_root {
        if root.join(&mod_candidate).is_file() {
            read_paths.insert(PathBuf::from(normalize_rel_path(
                &mod_candidate.to_string_lossy(),
            )));
            return;
        }
    }
    read_paths.insert(PathBuf::from(normalize_rel_path(
        &file_candidate.to_string_lossy(),
    )));
}

fn parse_python_imports(
    file: &str,
    line: &str,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    let file_dir = Path::new(file).parent().unwrap_or(Path::new(""));

    if let Some(rest) = line.strip_prefix("from ") {
        let Some((module_part, import_part)) = rest.split_once(" import ") else {
            return;
        };
        let module_part = module_part.trim();
        let dots = module_part.chars().take_while(|&c| c == '.').count();
        let remainder = &module_part[dots..];

        let mut base = if dots > 0 {
            let mut dir = file_dir.to_path_buf();
            for _ in 1..dots {
                if let Some(p) = dir.parent() {
                    dir = p.to_path_buf();
                }
            }
            dir
        } else {
            PathBuf::new()
        };

        if remainder.is_empty() {
            // `from . import foo, bar`
            for item in import_part.split(',') {
                let name = take_ident(item.trim().trim_start_matches('('));
                if !name.is_empty() {
                    push_python_module_path(&base, name, repo_root, read_paths);
                }
            }
        } else {
            for seg in remainder.split('.') {
                let seg = seg.trim();
                if !seg.is_empty() {
                    base.push(seg);
                }
            }
            push_python_path_candidates(&base, file_dir, dots > 0, repo_root, read_paths);
        }
        return;
    }

    if let Some(rest) = line.strip_prefix("import ") {
        for item in rest.split(',') {
            let module = item.split_whitespace().next().unwrap_or("").trim();
            if module.is_empty() {
                continue;
            }
            let rel: PathBuf = module.split('.').collect();
            push_python_path_candidates(&rel, file_dir, false, repo_root, read_paths);
        }
    }
}

fn push_python_module_path(
    base_dir: &Path,
    module: &str,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    let py_file = base_dir.join(format!("{module}.py"));
    let init_file = base_dir.join(module).join("__init__.py");
    if let Some(root) = repo_root {
        if root.join(&init_file).is_file() {
            read_paths.insert(PathBuf::from(normalize_rel_path(
                &init_file.to_string_lossy(),
            )));
            return;
        }
    }
    read_paths.insert(PathBuf::from(normalize_rel_path(
        &py_file.to_string_lossy(),
    )));
}

fn push_python_path_candidates(
    module_path: &Path,
    file_dir: &Path,
    is_relative: bool,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    let py_file = module_path.with_extension("py");
    let init_file = module_path.join("__init__.py");

    if let Some(root) = repo_root {
        if root.join(&py_file).is_file() {
            read_paths.insert(PathBuf::from(normalize_rel_path(
                &py_file.to_string_lossy(),
            )));
            return;
        }
        if root.join(&init_file).is_file() {
            read_paths.insert(PathBuf::from(normalize_rel_path(
                &init_file.to_string_lossy(),
            )));
            return;
        }
        if !is_relative && !file_dir.as_os_str().is_empty() {
            let sibling = file_dir.join(&py_file);
            if root.join(&sibling).is_file() {
                read_paths.insert(PathBuf::from(normalize_rel_path(
                    &sibling.to_string_lossy(),
                )));
                return;
            }
        }
    }

    let norm = normalize_rel_path(&py_file.to_string_lossy());
    if !norm.is_empty() {
        read_paths.insert(PathBuf::from(norm));
    }
}

fn parse_js_ts_imports(
    file: &str,
    line: &str,
    repo_root: Option<&Path>,
    read_paths: &mut BTreeSet<PathBuf>,
) {
    let file_dir = Path::new(file).parent().unwrap_or(Path::new(""));
    let default_ext = match Path::new(file).extension().and_then(|e| e.to_str()) {
        Some("ts" | "tsx") => "ts",
        Some("mjs") => "mjs",
        Some("cjs") => "cjs",
        _ => "js",
    };

    // Match `from './...'`, `from "../..."`, `import './...'`, or `require('./...')`.
    let mut specifiers: Vec<&str> = Vec::new();
    if let Some(after_from) = line.split(" from ").nth(1) {
        if let Some(spec) = extract_quoted_string(after_from.trim()) {
            specifiers.push(spec);
        }
    } else if let Some(after_import) = line.strip_prefix("import ") {
        if let Some(spec) = extract_quoted_string(after_import.trim()) {
            specifiers.push(spec);
        }
    }
    if let Some(after_req) = line.split("require(").nth(1) {
        if let Some(spec) = extract_quoted_string(after_req.trim()) {
            specifiers.push(spec);
        }
    }

    for spec in specifiers {
        if !(spec.starts_with("./") || spec.starts_with("../")) {
            continue;
        }
        let joined = file_dir.join(spec);
        let norm = normalize_rel_path(&joined.to_string_lossy());
        if norm.is_empty() {
            continue;
        }
        let candidate = PathBuf::from(&norm);
        if candidate.extension().is_some() {
            read_paths.insert(candidate);
            continue;
        }
        if let Some(root) = repo_root {
            let exts = ["ts", "tsx", "js", "jsx", "mjs", "cjs"];
            if let Some(found) = exts.iter().find_map(|ext| {
                let p = candidate.with_extension(ext);
                root.join(&p).is_file().then_some(p)
            }) {
                read_paths.insert(found);
                continue;
            }
            if let Some(found) = exts.iter().find_map(|ext| {
                let p = candidate.join(format!("index.{ext}"));
                root.join(&p).is_file().then_some(p)
            }) {
                read_paths.insert(found);
                continue;
            }
        }
        read_paths.insert(candidate.with_extension(default_ext));
    }
}

fn extract_quoted_string(s: &str) -> Option<&str> {
    let quote = s.chars().next().filter(|&c| c == '\'' || c == '"')?;
    let rest = &s[quote.len_utf8()..];
    let end = rest.find(quote)?;
    Some(&rest[..end])
}

fn extract_referenced_symbols(
    line: &str,
    write_symbols: &BTreeSet<String>,
    read_symbols: &mut BTreeSet<String>,
) {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("//")
        || trimmed.starts_with('#')
        || trimmed.starts_with("/*")
    {
        return;
    }

    // If this line defines a symbol, avoid counting the defined name itself as a read.
    let defined_on_line = defined_name(trimmed);

    // Strip line comments so comment prose doesn't pollute read_symbols.
    let code = trimmed
        .split("//")
        .next()
        .unwrap_or(trimmed)
        .split('#')
        .next()
        .unwrap_or(trimmed);

    let bytes = code.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if is_ident_start(bytes[i]) {
            let start = i;
            i += 1;
            while i < bytes.len() && is_ident_continue(bytes[i]) {
                i += 1;
            }
            let ident = &code[start..i];
            if ident.len() < 2
                || is_common_keyword(ident)
                || defined_on_line == Some(ident)
                || write_symbols.contains(ident)
            {
                continue;
            }

            // Look ahead past optional whitespace for call/path punctuation, or
            // look behind for `::` / `.` / `use` / `import`.
            let next_non_ws = code[i..].trim_start().as_bytes().first().copied();
            let prev_slice = code[..start].trim_end();
            let is_call = next_non_ws == Some(b'(');
            let is_path_member = prev_slice.ends_with("::") || code[i..].starts_with("::");
            let is_import_line = trimmed.starts_with("use ")
                || trimmed.starts_with("pub use ")
                || trimmed.starts_with("from ")
                || trimmed.starts_with("import ");

            if is_call || is_path_member || is_import_line {
                read_symbols.insert(ident.to_owned());
            }
        } else {
            i += 1;
        }
    }
}

fn normalize_rel_path(raw: &str) -> String {
    let cleaned = raw.replace('\\', "/");
    let mut parts: Vec<String> = Vec::new();
    for comp in Path::new(&cleaned).components() {
        match comp {
            Component::CurDir | Component::RootDir | Component::Prefix(_) => {}
            Component::ParentDir => {
                if parts.pop().is_none() {
                    return String::new();
                }
            }
            Component::Normal(seg) => {
                if let Some(s) = seg.to_str() {
                    if !s.is_empty() {
                        parts.push(s.to_owned());
                    }
                }
            }
        }
    }
    parts.join("/")
}

/// Manages `P` concurrent disjoint test-gate lanes backed by a TicToc
/// [`ConeLedger`].
///
/// Disjoint commits acquire parallel lanes without waiting on each other;
/// overlapping or write-skewed commits receive a [`LinearizeVerdict::Conflict`]
/// and serialize cleanly.
#[derive(Debug, Clone)]
pub struct GatePool {
    lanes: Vec<Option<DepCone>>,
    ledger: ConeLedger,
}

impl Default for GatePool {
    fn default() -> Self {
        Self::new(1)
    }
}

impl GatePool {
    /// Create a gate pool with `lanes` concurrent gate slots (minimum `1`).
    pub fn new(lanes: usize) -> Self {
        Self {
            lanes: vec![None; lanes.max(1)],
            ledger: ConeLedger::new(),
        }
    }

    /// Total configured gate lanes (`P`).
    pub fn lanes(&self) -> usize {
        self.lanes.len()
    }

    /// Number of lanes currently executing a test gate.
    pub fn busy_lanes(&self) -> usize {
        self.lanes.iter().filter(|slot| slot.is_some()).count()
    }

    /// Current TicToc [`ConeLedger`] tip version.
    pub fn tip_version(&self) -> u64 {
        self.ledger.tip_version()
    }

    /// Read-only view of the underlying [`ConeLedger`].
    pub fn ledger(&self) -> &ConeLedger {
        &self.ledger
    }

    /// Active [`DepCone`]s currently occupying busy lanes.
    pub fn active_cones(&self) -> Vec<DepCone> {
        self.lanes.iter().flatten().cloned().collect()
    }

    /// Attempt to acquire a gate lane for `cone` computed against `base_version`.
    ///
    /// Checks [`ConeLedger::can_linearize`] against all currently busy lanes.
    /// Returns `Ok(lane_index)` when disjoint and a free lane exists; otherwise
    /// returns `Err(LinearizeVerdict::Conflict { .. })`.
    pub fn try_acquire_disjoint(
        &mut self,
        base_version: u64,
        cone: &DepCone,
    ) -> Result<usize, LinearizeVerdict> {
        let active = self.active_cones();
        let verdict = self.ledger.can_linearize(base_version, cone, &active);
        if !verdict.is_disjoint() {
            return Err(verdict);
        }

        let Some(lane) = self.lanes.iter().position(Option::is_none) else {
            return Err(LinearizeVerdict::Conflict {
                reason: ConflictReason::ActiveGateConflict,
                overlapping_paths: BTreeSet::new(),
                overlapping_symbols: BTreeSet::new(),
            });
        };

        self.lanes[lane] = Some(cone.clone());
        Ok(lane)
    }

    /// Release `lane` after its gate finishes. If `landed_cone` is `Some`,
    /// advances the [`ConeLedger`] and returns the new `tip_version`; otherwise
    /// leaves the ledger unchanged and returns `None`.
    pub fn release_lane(&mut self, lane: usize, landed_cone: Option<DepCone>) -> Option<u64> {
        if let Some(slot) = self.lanes.get_mut(lane) {
            *slot = None;
        }
        landed_cone.map(|cone| self.ledger.record_landed(cone))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cochange::CoChangeGraph;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct SwiftTestRepo(PathBuf);

    impl SwiftTestRepo {
        fn new(label: &str) -> Self {
            static NONCE: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "swarm-gate-pool-{label}-{}-{}",
                std::process::id(),
                NONCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let repo = Self(root);
            repo.git(&["init", "--quiet"], 1_750_000_000);
            repo
        }

        fn git(&self, args: &[&str], unix_ts: i64) -> String {
            let ts = format!("{unix_ts} +0000");
            let out = git_command(&self.0)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@localhost",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .env("GIT_AUTHOR_DATE", &ts)
                .env("GIT_COMMITTER_DATE", &ts)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        fn commit_files(&self, files: &[(&str, &str)], msg: &str, unix_ts: i64) -> String {
            for (rel, body) in files {
                let full = self.0.join(rel);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(full, body).unwrap();
                self.git(&["add", rel], unix_ts);
            }
            self.git(&["commit", "--quiet", "-m", msg], unix_ts);
            self.git(&["rev-parse", "HEAD"], unix_ts)
        }

        fn commit_on_branch(
            &self,
            base: &str,
            branch: &str,
            files: &[(&str, &str)],
            msg: &str,
            unix_ts: i64,
        ) -> String {
            self.git(&["checkout", "--quiet", "-B", branch, base], unix_ts);
            let sha = self.commit_files(files, msg, unix_ts);
            self.git(&["checkout", "--quiet", base], unix_ts);
            sha
        }
    }

    impl Drop for SwiftTestRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn swift_extract_dep_cone_with_cochange_serializes_coupled_writers() {
        let repo = SwiftTestRepo::new("coupled");
        let base_ts = 1_750_000_000i64;

        // 4 commits coupling SalaryCap.swift <-> ContractEngine.swift (+ project.pbxproj).
        for i in 0..4 {
            repo.commit_files(
                &[
                    (
                        "Sources/SalaryCap.swift",
                        &format!("import Foundation\nfunc cap() -> Int {{ {i} }}\n"),
                    ),
                    (
                        "Sources/ContractEngine.swift",
                        &format!("import Foundation\nfunc contract() -> Int {{ {i} }}\n"),
                    ),
                    (
                        "App.xcodeproj/project.pbxproj",
                        &format!("// pbxproj {i}\n"),
                    ),
                ],
                &format!("cap+contract {i}"),
                base_ts + i * 3600,
            );
        }
        // 4 unrelated commits touching Unrelated.swift + project.pbxproj.
        let mut base = String::new();
        for i in 0..4 {
            base = repo.commit_files(
                &[
                    (
                        "Sources/Unrelated.swift",
                        &format!("import Foundation\nfunc ui() -> Int {{ {i} }}\n"),
                    ),
                    (
                        "App.xcodeproj/project.pbxproj",
                        &format!("// pbxproj ui {i}\n"),
                    ),
                ],
                &format!("ui {i}"),
                base_ts + 100_000 + i * 3600,
            );
        }

        let graph = CoChangeGraph::load_or_build(&repo.0).unwrap();

        // Confirm extract_imports_from_source produces no imports for Swift.
        let mut parsed_reads = BTreeSet::new();
        extract_imports_from_source(
            "Sources/SalaryCap.swift",
            "import Foundation\nimport ContractKit\n",
            Some(&repo.0),
            &mut parsed_reads,
        );
        assert!(parsed_reads.is_empty());

        let cap_commit = repo.commit_on_branch(
            &base,
            "worker-cap",
            &[(
                "Sources/SalaryCap.swift",
                "import Foundation\nfunc cap() -> Int { 99 }\n",
            )],
            "worker cap edit",
            base_ts + 200_000,
        );
        let contract_commit = repo.commit_on_branch(
            &base,
            "worker-contract",
            &[(
                "Sources/ContractEngine.swift",
                "import Foundation\nfunc contract() -> Int { 99 }\n",
            )],
            "worker contract edit",
            base_ts + 200_100,
        );
        let ui_commit = repo.commit_on_branch(
            &base,
            "worker-ui",
            &[(
                "Sources/Unrelated.swift",
                "import Foundation\nfunc ui() -> Int { 99 }\n",
            )],
            "worker ui edit",
            base_ts + 200_200,
        );

        // Without co-change, Swift files have no import edges so read_paths only has self.
        let cap_plain = extract_dep_cone(&repo.0, &base, &cap_commit).unwrap();
        let contract_plain = extract_dep_cone(&repo.0, &base, &contract_commit).unwrap();
        assert_eq!(
            cap_plain.read_paths,
            BTreeSet::from([PathBuf::from("Sources/SalaryCap.swift")])
        );
        assert_eq!(
            contract_plain.read_paths,
            BTreeSet::from([PathBuf::from("Sources/ContractEngine.swift")])
        );

        // With co-change, each cone adds its strongly coupled Swift neighbor to read_paths
        // (without adding it to write_paths and without pulling in project.pbxproj / Unrelated).
        let cap_cone =
            extract_dep_cone_with_cochange(&repo.0, &base, &cap_commit, Some(&graph)).unwrap();
        let contract_cone =
            extract_dep_cone_with_cochange(&repo.0, &base, &contract_commit, Some(&graph)).unwrap();
        let ui_cone =
            extract_dep_cone_with_cochange(&repo.0, &base, &ui_commit, Some(&graph)).unwrap();

        assert_eq!(
            cap_cone.write_paths,
            BTreeSet::from([PathBuf::from("Sources/SalaryCap.swift")])
        );
        assert!(cap_cone
            .read_paths
            .contains(&PathBuf::from("Sources/ContractEngine.swift")));
        assert!(!cap_cone
            .read_paths
            .contains(&PathBuf::from("App.xcodeproj/project.pbxproj")));
        assert!(!cap_cone
            .read_paths
            .contains(&PathBuf::from("Sources/Unrelated.swift")));

        assert_eq!(
            contract_cone.write_paths,
            BTreeSet::from([PathBuf::from("Sources/ContractEngine.swift")])
        );
        assert!(contract_cone
            .read_paths
            .contains(&PathBuf::from("Sources/SalaryCap.swift")));

        // GatePool serializes coupled Swift writers while allowing unrelated Swift work in parallel.
        let mut pool = GatePool::new(3);
        let lane_cap = pool.try_acquire_disjoint(0, &cap_cone).unwrap();

        let err = pool.try_acquire_disjoint(0, &contract_cone).unwrap_err();
        assert!(
            matches!(
                err,
                LinearizeVerdict::Conflict {
                    reason: ConflictReason::ActiveGateConflict,
                    ..
                }
            ),
            "expected ActiveGateConflict for coupled Swift writer, got {err:?}"
        );

        // Unrelated Swift file stays parallel in another gate lane.
        let lane_ui = pool.try_acquire_disjoint(0, &ui_cone).unwrap();
        assert_ne!(lane_cap, lane_ui);

        // Once cap lands at v1, contract (still based at v0) cannot linearize without rebasing.
        let v1 = pool.release_lane(lane_cap, Some(cap_cone)).unwrap();
        assert_eq!(v1, 1);
        let post_land = pool.try_acquire_disjoint(0, &contract_cone).unwrap_err();
        assert!(
            matches!(
                post_land,
                LinearizeVerdict::Conflict {
                    reason: ConflictReason::ReadWrite,
                    ..
                }
            ),
            "expected ReadWrite conflict after coupled peer landed, got {post_land:?}"
        );

        // After rebasing to v1, contract acquires cleanly.
        let lane_contract = pool.try_acquire_disjoint(v1, &contract_cone).unwrap();
        pool.release_lane(lane_ui, Some(ui_cone));
        pool.release_lane(lane_contract, Some(contract_cone));
    }

    #[test]
    fn swift_cochange_allows_read_read_parallelism_and_blocks_shared_writer() {
        let repo = SwiftTestRepo::new("read-read");
        let base_ts = 1_750_000_000i64;
        let mut ts = base_ts;

        // FeatureA co-changes with SharedModel (4 commits).
        for i in 0..4 {
            ts += 3600;
            repo.commit_files(
                &[
                    ("Sources/FeatureA.swift", &format!("let a = {i}\n")),
                    ("Sources/SharedModel.swift", &format!("let sm_a = {i}\n")),
                ],
                &format!("featA+model {i}"),
                ts,
            );
        }
        // FeatureB co-changes with SharedModel (4 commits), never with FeatureA.
        for i in 0..4 {
            ts += 3600;
            repo.commit_files(
                &[
                    ("Sources/FeatureB.swift", &format!("let b = {i}\n")),
                    ("Sources/SharedModel.swift", &format!("let sm_b = {i}\n")),
                ],
                &format!("featB+model {i}"),
                ts,
            );
        }
        // Unrelated commits so lift(FeatureA/B, SharedModel) >= 1.5.
        let mut base = String::new();
        for i in 0..10 {
            ts += 3600;
            base = repo.commit_files(
                &[("Sources/Other.swift", &format!("let other = {i}\n"))],
                &format!("other {i}"),
                ts,
            );
        }

        let graph = CoChangeGraph::load_or_build(&repo.0).unwrap();

        let commit_a = repo.commit_on_branch(
            &base,
            "worker-a",
            &[("Sources/FeatureA.swift", "let a = 999\n")],
            "edit A",
            ts + 100,
        );
        let commit_b = repo.commit_on_branch(
            &base,
            "worker-b",
            &[("Sources/FeatureB.swift", "let b = 999\n")],
            "edit B",
            ts + 200,
        );
        let commit_model = repo.commit_on_branch(
            &base,
            "worker-model",
            &[("Sources/SharedModel.swift", "let sm = 999\n")],
            "edit SharedModel",
            ts + 300,
        );

        let cone_a =
            extract_dep_cone_with_cochange(&repo.0, &base, &commit_a, Some(&graph)).unwrap();
        let cone_b =
            extract_dep_cone_with_cochange(&repo.0, &base, &commit_b, Some(&graph)).unwrap();
        let cone_model =
            extract_dep_cone_with_cochange(&repo.0, &base, &commit_model, Some(&graph)).unwrap();

        // Both FeatureA and FeatureB pull SharedModel into read_paths only.
        assert!(cone_a
            .read_paths
            .contains(&PathBuf::from("Sources/SharedModel.swift")));
        assert!(cone_b
            .read_paths
            .contains(&PathBuf::from("Sources/SharedModel.swift")));
        assert!(!cone_a
            .read_paths
            .contains(&PathBuf::from("Sources/FeatureB.swift")));
        assert!(!cone_b
            .read_paths
            .contains(&PathBuf::from("Sources/FeatureA.swift")));

        // Read-read sharing of SharedModel allows FeatureA and FeatureB to run concurrently!
        let mut pool = GatePool::new(3);
        let lane_a = pool.try_acquire_disjoint(0, &cone_a).unwrap();
        let lane_b = pool.try_acquire_disjoint(0, &cone_b).unwrap();
        assert_ne!(lane_a, lane_b);

        // Writing SharedModel while FeatureA/FeatureB are active conflicts.
        let model_active_err = pool.try_acquire_disjoint(0, &cone_model).unwrap_err();
        assert!(matches!(
            model_active_err,
            LinearizeVerdict::Conflict {
                reason: ConflictReason::ActiveGateConflict,
                ..
            }
        ));

        // After FeatureA lands, FeatureB still linearizes cleanly (read-read),
        // while writing SharedModel from base 0 is rejected (WriteSkew / ReadWrite).
        pool.release_lane(lane_a, Some(cone_a));
        pool.release_lane(lane_b, Some(cone_b));
        let model_stale = pool.ledger().can_linearize(0, &cone_model, &[]);
        assert!(
            matches!(
                model_stale,
                LinearizeVerdict::Conflict {
                    reason: ConflictReason::WriteSkew | ConflictReason::ReadWrite,
                    ..
                }
            ),
            "expected conflict for writer to co-changed SharedModel, got {model_stale:?}"
        );
    }

    #[test]
    fn expand_cone_excludes_write_paths_and_enforces_conf_and_top_k() {
        let repo = SwiftTestRepo::new("bounds");
        let base_ts = 1_750_000_000i64;
        let mut ts = base_ts;

        // 1) Low-confidence pair: Anchor + Weak co-change 3 times, Anchor alone 5 times.
        //    conf(Anchor -> Weak) ~= 3 / (8 + 1) = 0.333 < 0.35.
        for i in 0..3 {
            ts += 3600;
            repo.commit_files(
                &[
                    ("Sources/Anchor.swift", &format!("let a = {i}\n")),
                    ("Sources/Weak.swift", &format!("let w = {i}\n")),
                ],
                &format!("anchor+weak {i}"),
                ts,
            );
        }
        for i in 0..5 {
            ts += 3600;
            repo.commit_files(
                &[("Sources/Anchor.swift", &format!("let solo = {i}\n"))],
                &format!("anchor solo {i}"),
                ts,
            );
        }

        // 2) Strongly coupled pair to verify write_paths exclusion.
        for i in 0..4 {
            ts += 3600;
            repo.commit_files(
                &[
                    ("Sources/PairA.swift", &format!("let pa = {i}\n")),
                    ("Sources/PairB.swift", &format!("let pb = {i}\n")),
                ],
                &format!("pair {i}"),
                ts,
            );
        }
        // Unrelated commits to ensure lift >= 1.5 for both pairs.
        for i in 0..12 {
            ts += 3600;
            repo.commit_files(
                &[("Sources/Noise.swift", &format!("let n = {i}\n"))],
                &format!("noise {i}"),
                ts,
            );
        }

        let graph = CoChangeGraph::load_or_build(&repo.0).unwrap();

        // Sanity-check that Anchor -> Weak passes 0.30 but stays below GATE_COCHANGE_MIN_CONF (0.35).
        let at_30 = graph.neighbors("Sources/Anchor.swift", 0.30, 8);
        assert!(
            at_30
                .iter()
                .any(|n| n.path == "Sources/Weak.swift" && n.confidence < GATE_COCHANGE_MIN_CONF),
            "expected Anchor -> Weak confidence in [0.30, 0.35): {at_30:?}"
        );

        // Anchor -> Weak has conf ~= 0.333 (< 0.35), so it must NOT be added to read_paths.
        let mut anchor_cone = DepCone::new().with_write_path("Sources/Anchor.swift");
        expand_cone_with_cochange(&mut anchor_cone, &graph);
        assert!(
            !anchor_cone
                .read_paths
                .contains(&PathBuf::from("Sources/Weak.swift")),
            "expected neighbor below 0.35 confidence to be excluded: {:?}",
            anchor_cone.read_paths
        );

        // Reverse direction Weak -> Anchor has conf ~= 0.75 (>= 0.35), so it IS added.
        let mut weak_cone = DepCone::new().with_write_path("Sources/Weak.swift");
        expand_cone_with_cochange(&mut weak_cone, &graph);
        assert!(weak_cone
            .read_paths
            .contains(&PathBuf::from("Sources/Anchor.swift")));

        // When both PairA and PairB are already in write_paths, expand_cone_with_cochange
        // must NOT insert either into read_paths.
        let mut both_written = DepCone::new()
            .with_write_path("Sources/PairA.swift")
            .with_write_path("Sources/PairB.swift");
        expand_cone_with_cochange(&mut both_written, &graph);
        assert!(
            both_written.read_paths.is_empty(),
            "expected neighbors already in write_paths to be excluded from read_paths: {:?}",
            both_written.read_paths
        );
    }

    fn touch_diff(files: &[&str]) -> String {
        files
            .iter()
            .map(|f| {
                format!(
                    "diff --git a/{f} b/{f}\n--- a/{f}\n+++ b/{f}\n@@ -1 +1 @@\n-fn a() {{}}\n+fn b() {{}}\n"
                )
            })
            .collect()
    }

    #[test]
    fn dep_cone_scan_reads_only_bounded_regular_files_in_the_checkout() {
        let repo = SwiftTestRepo::new("dep-scan-nofollow");
        let root = &repo.0;
        let outside = root.with_extension("outside.rs");
        fs::write(&outside, "mod outside_secret;\n").unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::write(root.join("src/real.rs"), "mod helper;\n").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("src/linked.rs")).unwrap();
        let mut big = b"mod big_helper;\n".to_vec();
        big.resize(MAX_DEP_SCAN_BYTES as usize + 1, b'\n');
        fs::write(root.join("src/big.rs"), big).unwrap();

        let diff = touch_diff(&["src/real.rs", "src/linked.rs", "src/big.rs"]);
        let cone = extract_dep_cone_from_diff(&diff, Some(root));
        let reads = |p: &str| cone.read_paths.contains(&PathBuf::from(p));
        assert!(reads("src/helper.rs"), "{:?}", cone.read_paths);
        assert!(
            !reads("src/outside_secret.rs"),
            "a symlink in the checkout was followed: {:?}",
            cone.read_paths
        );
        assert!(
            !reads("src/big_helper.rs"),
            "a file over the scan bound was read: {:?}",
            cone.read_paths
        );
        let _ = fs::remove_file(outside);
    }
}
