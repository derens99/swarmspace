//! Affected-test selection: narrow a test command to what a change can reach.
//!
//! Every doubt resolves to the full `base_test_cmd`: unknown files, shell
//! syntax we do not rewrite, or manifest shapes we cannot follow.

pub mod native;

use crate::syntax;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

/// The test command to run for a change, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AffectedSelection {
    /// The narrowed or fallback test command.
    pub command: String,
    pub narrowed: bool,
    pub reason: String,
    /// Selected crates or test files.
    pub targets: Vec<String>,
    /// Learned sensitive test IDs from repository run memory, ranked by causal hit count.
    pub learned_tests: Vec<String>,
}

/// Narrow `base_test_cmd` to the Cargo crates or Python/JS test files affected
/// by `changed_files` (repo-relative paths).
pub fn select_affected_test_cmd(
    repo: &Path,
    changed_files: &[String],
    base_test_cmd: &str,
) -> AffectedSelection {
    match select(repo, changed_files, base_test_cmd) {
        Ok(selection) => selection,
        Err(reason) => AffectedSelection {
            command: base_test_cmd.to_owned(),
            narrowed: false,
            reason,
            targets: Vec::new(),
            learned_tests: Vec::new(),
        },
    }
}

/// Like [`select_affected_test_cmd`], enriched with learned causal `file -> test`
/// sensitivity edges from `memory_dir`.
///
/// Static safety always takes precedence: required static targets are never
/// dropped, and runners without sound static dependency mapping (such as
/// `swift test` or `go test`) keep the full `base_test_cmd` while surfacing
/// ranked `learned_tests` for prioritization and `$SWARM_LEARNED_TESTS`.
pub fn select_affected_test_cmd_with_memory(
    repo: &Path,
    changed_files: &[String],
    base_test_cmd: &str,
    memory_dir: Option<&Path>,
) -> AffectedSelection {
    let mut selection = select_affected_test_cmd(repo, changed_files, base_test_cmd);
    let safe_paths = !changed_files.is_empty()
        && changed_files.iter().all(|f| {
            let norm = f.strip_prefix("./").unwrap_or(f);
            !norm.is_empty() && !norm.starts_with('/') && !norm.split('/').any(|part| part == "..")
        });
    if !safe_paths {
        return selection;
    }
    let learned = memory_dir
        .map(|dir| crate::assist::learned_tests_for_files(dir, changed_files, 32))
        .unwrap_or_default();
    if !learned.is_empty() {
        if !selection.narrowed
            && selection.reason == "unrecognized test runner"
            && is_clean_known_runner(base_test_cmd)
        {
            selection.reason = format!(
                "unrecognized test runner (full suite kept for safety; {} learned sensitive tests available)",
                learned.len()
            );
        }
        selection.learned_tests = learned;
    }
    selection
}

fn has_unsafe_shell_syntax(cmd: &str) -> bool {
    if cmd.contains([
        '\'', '"', '`', '$', ';', '|', '(', ')', '<', '>', '#', '\\', '\n',
    ]) {
        return true;
    }
    cmd.split_whitespace().any(|t| t != "&&" && t.contains('&'))
}

fn is_clean_known_runner(cmd: &str) -> bool {
    if has_unsafe_shell_syntax(cmd) {
        return false;
    }
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let is_swift =
        find_runner(&tokens, &["swift"]).is_some_and(|at| tokens.get(at + 1) == Some(&"test"));
    let is_go = find_runner(&tokens, &["go"]).is_some_and(|at| tokens.get(at + 1) == Some(&"test"));
    let is_pytest = find_runner(&tokens, &["pytest"]).is_some();
    let is_cargo = (0..tokens.len()).any(|i| {
        tokens[i] == "cargo" && {
            let next = i + 1 + usize::from(tokens.get(i + 1).is_some_and(is_toolchain));
            tokens.get(next) == Some(&"test")
                || (tokens.get(next) == Some(&"nextest") && tokens.get(next + 1) == Some(&"run"))
        }
    });
    is_swift || is_go || is_pytest || is_cargo
}

/// `Err` carries the reason for falling back to the full command.
type Selected = Result<AffectedSelection, String>;

fn select(repo: &Path, changed_files: &[String], cmd: &str) -> Selected {
    if changed_files.is_empty() {
        return Err("no changed files".to_owned());
    }
    if has_unsafe_shell_syntax(cmd) {
        return Err("test command uses shell syntax that is not rewritten".to_owned());
    }
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let changed: Vec<&str> = changed_files
        .iter()
        .map(|f| f.strip_prefix("./").unwrap_or(f))
        .collect();
    if changed
        .iter()
        .any(|f| f.starts_with('/') || f.split('/').any(|part| part == ".."))
    {
        return Err("changed path is not repo-relative".to_owned());
    }

    let cargo: Vec<usize> = (0..tokens.len())
        .filter_map(|i| {
            if tokens[i] != "cargo" {
                return None;
            }
            let next = i + 1 + usize::from(tokens.get(i + 1).is_some_and(is_toolchain));
            if tokens.get(next) == Some(&"test") {
                Some(next)
            } else if tokens.get(next) == Some(&"nextest") && tokens.get(next + 1) == Some(&"run") {
                Some(next + 1)
            } else {
                None
            }
        })
        .collect();
    match cargo.as_slice() {
        [] => {}
        [sub_at] => {
            return select_cargo(repo, &changed, &tokens, *sub_at);
        }
        _ => return Err("multiple `cargo test` invocations".to_owned()),
    }

    if let Some(at) = find_runner(&tokens, &["pytest"]) {
        return select_python(repo, &changed, &tokens, at, false);
    }
    if let Some(at) = find_runner(&tokens, &["unittest"]) {
        if at >= 2 && tokens[at - 1] == "-m" && tokens[at - 2].starts_with("python") {
            return select_python(repo, &changed, &tokens, at, true);
        }
    }
    if let Some(at) = find_runner(&tokens, &["vitest", "jest"]) {
        return select_js(repo, &changed, &tokens, at);
    }
    Err("unrecognized test runner".to_owned())
}

fn is_toolchain(token: &&str) -> bool {
    token.starts_with('+')
}

/// Index of a runner word that is in command position (possibly behind a
/// launcher such as `uv run` or `npx`).
fn find_runner(tokens: &[&str], names: &[&str]) -> Option<usize> {
    const LAUNCHERS: &[&str] = &[
        "uv", "run", "poetry", "python", "python3", "-m", "npx", "pnpm", "yarn", "exec", "bunx",
    ];
    (0..tokens.len()).find(|&i| {
        names.contains(&tokens[i])
            && tokens[..i]
                .iter()
                .rev()
                .take_while(|t| **t != "&&")
                .all(|t| LAUNCHERS.contains(t) || t.contains('='))
    })
}

fn segment_end(tokens: &[&str], from: usize) -> usize {
    tokens[from..]
        .iter()
        .position(|t| *t == "&&")
        .map_or(tokens.len(), |p| from + p)
}

fn narrowed(command: Vec<&str>, reason: &str, targets: Vec<String>) -> AffectedSelection {
    AffectedSelection {
        command: command.join(" "),
        narrowed: true,
        reason: reason.to_owned(),
        targets,
        learned_tests: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Cargo
// ---------------------------------------------------------------------------

use crate::toml_lite::{inline_field, quoted_strings, read_toml, RawEntry as Entry};

/// Join and normalize a `/`-separated relative path; `None` if it leaves the repo.
fn join_rel(base: &str, rel: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|p| !p.is_empty()).collect();
    for part in rel.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// A dependency as written in a manifest: candidate crate names and path.
#[derive(Default)]
struct Dep {
    names: Vec<String>,
    path: Option<String>,
}

/// Dependencies declared in any table accepted by `is_dep_table`, keyed by the
/// name used in the manifest.
fn manifest_deps(
    tables: &[String],
    entries: &[Entry],
    is_dep_table: impl Fn(&str) -> bool,
) -> BTreeMap<String, Dep> {
    let mut deps: BTreeMap<String, Dep> = BTreeMap::new();
    let split_named = |table: &str| -> Option<String> {
        let (parent, name) = table.rsplit_once('.')?;
        is_dep_table(parent).then(|| name.to_owned())
    };
    // `[dependencies.foo]` with no keys we care about still declares `foo`.
    for name in tables.iter().filter_map(|t| split_named(t)) {
        deps.entry(name).or_default();
    }
    for entry in entries {
        let (name, field) = if is_dep_table(&entry.table) {
            match entry.key.split_once('.') {
                Some((name, field)) => (name.to_owned(), Some(field)),
                None => (entry.key.clone(), None),
            }
        } else if let Some(name) = split_named(&entry.table) {
            (name, Some(entry.key.as_str()))
        } else {
            continue;
        };
        let dep = deps.entry(name).or_default();
        let (path, package) = match field {
            None => (
                inline_field(&entry.value, "path"),
                inline_field(&entry.value, "package"),
            ),
            Some("path") => (quoted_strings(&entry.value).into_iter().next(), None),
            Some("package") => (None, quoted_strings(&entry.value).into_iter().next()),
            Some(_) => (None, None),
        };
        dep.path = path.or(dep.path.take());
        dep.names.extend(package);
    }
    for (key, dep) in &mut deps {
        dep.names.push(key.clone());
    }
    deps
}

fn is_member_dep_table(table: &str) -> bool {
    let last = table.rsplit('.').next().unwrap_or("");
    matches!(
        last,
        "dependencies" | "dev-dependencies" | "build-dependencies"
    ) && (table == last || table.starts_with("target."))
}

struct Crate {
    name: String,
    /// Repo-relative directory; empty for a root package.
    dir: String,
    /// Names of workspace crates this one depends on.
    deps: BTreeSet<String>,
}

/// Largest `Cargo.toml` read from a checkout; a larger one counts as missing.
const MANIFEST_MAX: u64 = 4 * 1024 * 1024;

fn clean_rel(relative: &str) -> Option<&str> {
    if relative.starts_with('/') || relative.split('/').any(|part| part == "..") {
        return None;
    }
    Some(relative.trim_start_matches("./"))
}

/// Whether `relative` is a regular file in the checkout at `root`.
fn is_tree_file(root: &crate::worker_git::TreeRoot, relative: &str) -> bool {
    clean_rel(relative).is_some_and(|rel| root.is_file(rel))
}

/// Whether `relative` is a real directory in the checkout at `root` (`""` is
/// the checkout itself).
fn is_tree_dir(root: &crate::worker_git::TreeRoot, relative: &str) -> bool {
    clean_rel(relative).is_some_and(|rel| root.is_dir(rel))
}

/// Whether something named `Cargo.toml` exists in `dir`, or a symlink sits on
/// the path to it. A link on the way counts as present, so that reading that
/// manifest fails rather than the crate being skipped.
fn has_manifest_entry(root: &crate::worker_git::TreeRoot, dir: &str) -> bool {
    let Some(rel) = join_rel(dir, "Cargo.toml") else {
        return false;
    };
    match root.entry_kind(&rel) {
        Ok(_) => true,
        Err(e) => e.kind() != io::ErrorKind::NotFound,
    }
}

/// The text of the `Cargo.toml` of the crate at `dir` (`""` for the root), read
/// through the descriptor-walk no-follow helpers. `None` if it is missing, is a
/// link or other non-file, is not UTF-8, or is larger than `MANIFEST_MAX`.
fn read_manifest(root: &crate::worker_git::TreeRoot, dir: &str) -> Option<String> {
    let relative = join_rel(dir, "Cargo.toml")?;
    let bytes = root.read(relative, MANIFEST_MAX).ok()?;
    String::from_utf8(bytes).ok()
}

fn expand_member(root: &crate::worker_git::TreeRoot, pattern: &str) -> Result<Vec<String>, String> {
    let unsupported = || format!("unsupported workspace member pattern '{pattern}'");
    if !pattern.contains(['*', '?', '[']) {
        return join_rel("", pattern)
            .map(|p| vec![p])
            .ok_or_else(unsupported);
    }
    let parent = pattern.strip_suffix('*').ok_or_else(unsupported)?;
    if parent.contains(['*', '?', '[']) || !(parent.is_empty() || parent.ends_with('/')) {
        return Err(unsupported());
    }
    let parent = join_rel("", parent).ok_or_else(unsupported)?;
    if !is_tree_dir(root, &parent) {
        return Err(unsupported());
    }
    let listing = root.list_dir(&parent).map_err(|_| unsupported())?;
    let mut members = Vec::new();
    for entry_name in listing {
        let Some(dir) = entry_name.to_str().and_then(|name| join_rel(&parent, name)) else {
            continue;
        };
        if is_tree_file(root, &format!("{dir}/Cargo.toml")) {
            members.push(dir);
        } else if has_manifest_entry(root, &dir) {
            // Skipping a member whose manifest is a link could miss its tests.
            return Err(format!("cannot read manifest of member '{dir}'"));
        }
    }
    Ok(members)
}

/// Workspace crates: listed members, the root package, and (as Cargo does) any
/// in-repo path dependency of those.
fn load_workspace(repo: &Path) -> Result<Vec<Crate>, String> {
    let tree = crate::worker_git::open_tree(repo).map_err(|_| "no root Cargo.toml".to_owned())?;
    let root = read_manifest(&tree, "").ok_or_else(|| "no root Cargo.toml".to_owned())?;
    let (tables, entries) = read_toml(&root);
    if !tables
        .iter()
        .any(|t| t == "workspace" || t.starts_with("workspace."))
    {
        return Err("Cargo.toml defines no [workspace]".to_owned());
    }
    let list = |key: &str| -> Vec<String> {
        entries
            .iter()
            .filter(|e| e.table == "workspace" && e.key == key)
            .flat_map(|e| quoted_strings(&e.value))
            .collect()
    };
    let excluded: BTreeSet<String> = list("exclude")
        .iter()
        .filter_map(|p| join_rel("", p))
        .collect();
    let shared = manifest_deps(&tables, &entries, |t| t == "workspace.dependencies");

    let mut queue = Vec::new();
    for pattern in list("members") {
        queue.extend(expand_member(&tree, &pattern)?);
    }
    if tables.iter().any(|t| t == "package") {
        queue.push(String::new());
    }

    let mut seen = BTreeSet::new();
    let mut found: Vec<(String, String, Vec<Dep>)> = Vec::new();
    while let Some(dir) = queue.pop() {
        if excluded.contains(&dir) || !seen.insert(dir.clone()) {
            continue;
        }
        let manifest = read_manifest(&tree, &dir)
            .ok_or_else(|| format!("cannot read manifest of member '{dir}'"))?;
        let (tables, entries) = read_toml(&manifest);
        let name = entries
            .iter()
            .find(|e| e.table == "package" && e.key == "name")
            .and_then(|e| quoted_strings(&e.value).into_iter().next())
            .ok_or_else(|| format!("member '{dir}' has no package name"))?;
        let mut deps = Vec::new();
        for (key, mut dep) in manifest_deps(&tables, &entries, is_member_dep_table) {
            let mut path = dep.path.as_ref().and_then(|p| join_rel(&dir, p));
            // `workspace = true` inherits the root's path and package rename.
            if let Some(inherited) = shared.get(&key) {
                dep.names.extend(inherited.names.iter().cloned());
                path = path.or_else(|| inherited.path.as_ref().and_then(|p| join_rel("", p)));
            }
            if let Some(ref p) = path {
                if has_manifest_entry(&tree, p) {
                    queue.push(p.clone());
                }
            }
            dep.path = path;
            deps.push(dep);
        }
        found.push((name, dir, deps));
    }

    let by_dir: BTreeMap<&str, &str> = found
        .iter()
        .map(|(name, dir, _)| (dir.as_str(), name.as_str()))
        .collect();
    let names: BTreeSet<&str> = by_dir.values().copied().collect();
    Ok(found
        .iter()
        .map(|(name, dir, deps)| Crate {
            name: name.clone(),
            dir: dir.clone(),
            deps: deps
                .iter()
                .flat_map(|dep| {
                    let by_path = dep.path.as_deref().and_then(|p| by_dir.get(p).copied());
                    dep.names
                        .iter()
                        .filter_map(|n| names.get(n.as_str()).copied())
                        .chain(by_path)
                })
                .filter(|d| d != name)
                .map(str::to_owned)
                .collect(),
        })
        .collect())
}

fn owning_crate<'a>(crates: &'a [Crate], file: &str) -> Option<&'a Crate> {
    crates
        .iter()
        .filter(|c| {
            if c.dir.is_empty() {
                // A root package owns only its conventional source locations.
                file == "build.rs"
                    || ["src/", "tests/", "benches/", "examples/"]
                        .iter()
                        .any(|p| file.starts_with(p))
            } else {
                file.strip_prefix(&c.dir)
                    .is_some_and(|rest| rest.starts_with('/'))
            }
        })
        .max_by_key(|c| c.dir.len())
}

fn select_cargo(repo: &Path, changed: &[&str], tokens: &[&str], test_at: usize) -> Selected {
    let end = segment_end(tokens, test_at);
    let args = &tokens[test_at + 1..end];
    let cargo_args = args.iter().take_while(|a| **a != "--");
    for arg in cargo_args {
        if arg.starts_with("-p") || arg.starts_with("--package") {
            return Err("command already selects packages".to_owned());
        }
        if arg.starts_with("--manifest-path") || arg.starts_with("--exclude") {
            return Err(format!("command uses {arg}"));
        }
    }
    if let Some(file) = changed.iter().find(|f| {
        matches!(
            **f,
            "Cargo.toml" | "Cargo.lock" | "rust-toolchain.toml" | "rust-toolchain"
        ) || f.starts_with(".cargo/")
    }) {
        return Err(format!("workspace-wide file changed: {file}"));
    }

    let crates = load_workspace(repo)?;
    let mut affected = BTreeSet::new();
    for file in changed {
        let owner = owning_crate(&crates, file)
            .ok_or_else(|| format!("changed file outside any workspace crate: {file}"))?;
        affected.insert(owner.name.clone());
    }
    loop {
        let more: Vec<String> = crates
            .iter()
            .filter(|c| !affected.contains(&c.name) && !c.deps.is_disjoint(&affected))
            .map(|c| c.name.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        affected.extend(more);
    }
    if affected.len() >= crates.len() {
        return Err("every workspace crate is affected".to_owned());
    }

    let mut command = tokens[..=test_at].to_vec();
    for name in &affected {
        command.extend(["-p", name.as_str()]);
    }
    let mut passthrough = false;
    for arg in args {
        passthrough |= *arg == "--";
        if passthrough || !matches!(*arg, "--all" | "--workspace") {
            command.push(arg);
        }
    }
    command.extend_from_slice(&tokens[end..]);
    Ok(narrowed(
        command,
        "changed crates and their reverse dependencies",
        affected.iter().cloned().collect(),
    ))
}

// ---------------------------------------------------------------------------
// Python and JS/TS
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum TestRunner {
    Python,
    Js,
}

fn test_targets(
    tree: &crate::worker_git::TreeRoot,
    changed: &[&str],
    runner: TestRunner,
) -> Result<BTreeSet<String>, String> {
    const TEST_MAX: u64 = 4 * 1024 * 1024;
    let mut targets = BTreeSet::new();
    for &file in changed {
        let name = file.rsplit('/').next().unwrap_or(file);
        let config = match runner {
            TestRunner::Python => matches!(
                name,
                "pyproject.toml" | "setup.py" | "setup.cfg" | "conftest.py"
            ),
            TestRunner::Js => {
                matches!(name, "package.json" | "tsconfig.json")
                    || name.starts_with("vitest.config.")
                    || name.starts_with("jest.config.")
            }
        };
        if config {
            return Err(format!("test configuration changed: {file}"));
        }
        let Some((stem, ext)) = name.rsplit_once('.') else {
            return Err(format!("no test mapping for {file}"));
        };
        // The shared classifier includes helper directories and conventions
        // from other languages. Require a runner-specific filename as well.
        let discoverable = match runner {
            TestRunner::Python if ext == "py" => {
                stem.starts_with("test_") || stem.ends_with("_test")
            }
            TestRunner::Js if JS_EXTS.contains(&ext) => {
                stem.ends_with(".test") || stem.ends_with(".spec")
            }
            _ => return Err(format!("no test mapping for {file}")),
        };
        // A sibling test cannot rule out other direct or transitive importers.
        if !syntax::is_test_path(file) || !discoverable {
            return Err(format!("full suite required for source change: {file}"));
        }
        let bytes = tree
            .read(file, TEST_MAX)
            .map_err(|e| format!("cannot read test file {file}: {e}"))?;
        let source = std::str::from_utf8(&bytes)
            .map_err(|_| format!("invalid UTF-8 in test file: {file}"))?;
        // Lexical evidence can veto narrowing, never establish coverage.
        let code = syntax::mask_non_code(source, file);
        if source.contains('\0') || !syntax::balanced(&code) {
            return Err(format!("cannot safely analyze test file: {file}"));
        }
        let shared =
            code.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|word| match runner {
                    TestRunner::Python => matches!(word, "pytest_plugins" | "__all__"),
                    TestRunner::Js => matches!(word, "export" | "exports"),
                });
        if shared {
            return Err(format!("test file may provide shared code: {file}"));
        }
        targets.insert(file.to_owned());
    }
    Ok(targets)
}

/// Targets are spliced into a shell command, so only plain paths qualify.
fn is_shell_safe(path: &str) -> bool {
    !path.starts_with('-')
        && path
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "_./-@+".contains(c))
}

/// Replace the runner's positional paths with `targets`, keeping known flags.
/// Fails if an existing path argument would not have included every target.
fn retarget(
    tree: &crate::worker_git::TreeRoot,
    tokens: &[&str],
    first_arg: usize,
    flags: &[&str],
    targets: BTreeSet<String>,
) -> Selected {
    if let Some(bad) = targets.iter().find(|t| !is_shell_safe(t)) {
        return Err(format!("test path needs shell quoting: {bad}"));
    }
    let end = segment_end(tokens, first_arg);
    let mut command = tokens[..first_arg].to_vec();
    let mut kept = Vec::new();
    let mut scopes = Vec::new();
    for arg in &tokens[first_arg..end] {
        if flags.contains(arg) || (arg.starts_with("--") && arg.contains('=')) {
            kept.push(*arg);
        } else if !arg.starts_with('-') && (is_tree_file(tree, arg) || is_tree_dir(tree, arg)) {
            scopes.push(arg.trim_start_matches("./").trim_end_matches('/'));
        } else {
            return Err(format!("unrecognized test argument: {arg}"));
        }
    }
    let in_scope = |t: &String| {
        scopes.is_empty()
            || scopes.iter().any(|s| {
                *s == "." || t == s || t.strip_prefix(s).is_some_and(|r| r.starts_with('/'))
            })
    };
    if !targets.iter().all(in_scope) {
        return Err("affected tests fall outside the command's test paths".to_owned());
    }
    command.extend(targets.iter().map(String::as_str));
    command.extend(kept);
    command.extend_from_slice(&tokens[end..]);
    Ok(narrowed(
        command,
        "changed files map to existing tests",
        targets.iter().cloned().collect(),
    ))
}

fn select_python(
    repo: &Path,
    changed: &[&str],
    tokens: &[&str],
    runner: usize,
    unittest: bool,
) -> Selected {
    let tree = crate::worker_git::open_tree(repo).map_err(|e| e.to_string())?;
    let targets = test_targets(&tree, changed, TestRunner::Python)?;

    if !unittest {
        const FLAGS: &[&str] = &[
            "-q",
            "-qq",
            "-v",
            "-vv",
            "-x",
            "-s",
            "--quiet",
            "--verbose",
            "--exitfirst",
        ];
        return retarget(&tree, tokens, runner + 1, FLAGS, targets);
    }

    // `unittest discover -s DIR` becomes `unittest FILE...`.
    let end = segment_end(tokens, runner);
    let mut rewritten = tokens[..=runner].to_vec();
    let mut args = tokens[runner + 1..end].iter().copied().peekable();
    let discover = args.next_if_eq(&"discover").is_some();
    while let Some(arg) = args.next() {
        match arg {
            "-s" | "--start-directory" if discover => {
                let dir = args.next().ok_or("missing discover directory")?;
                rewritten.push(dir);
            }
            "-t" | "--top-level-directory" if discover && args.next_if_eq(&".").is_some() => {}
            other => rewritten.push(other),
        }
    }
    rewritten.extend_from_slice(&tokens[end..]);
    retarget(
        &tree,
        &rewritten,
        runner + 1,
        &["-v", "-q", "-f", "-b", "--verbose", "--quiet", "--failfast"],
        targets,
    )
}

const JS_EXTS: &[&str] = &["ts", "tsx", "js", "jsx", "mjs", "cjs", "mts", "cts"];

fn select_js(repo: &Path, changed: &[&str], tokens: &[&str], runner: usize) -> Selected {
    let tree = crate::worker_git::open_tree(repo).map_err(|e| e.to_string())?;
    let targets = test_targets(&tree, changed, TestRunner::Js)?;

    // `vitest run` is a subcommand, not a path.
    let first_arg = runner
        + 1
        + usize::from(tokens[runner] == "vitest" && tokens.get(runner + 1) == Some(&"run"));
    const FLAGS: &[&str] = &[
        "--ci",
        "--coverage",
        "--run",
        "--runInBand",
        "--silent",
        "--verbose",
    ];
    retarget(&tree, tokens, first_arg, FLAGS, targets)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct Repo(PathBuf);

    impl Repo {
        fn new(files: &[(&str, &str)]) -> Self {
            static NONCE: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "swarm-affected-{}-{}",
                std::process::id(),
                NONCE.fetch_add(1, Ordering::Relaxed)
            ));
            for (path, content) in files {
                let full = root.join(path);
                fs::create_dir_all(full.parent().unwrap()).unwrap();
                fs::write(full, content).unwrap();
            }
            Self(root)
        }

        fn select(&self, changed: &[&str], cmd: &str) -> AffectedSelection {
            let changed: Vec<String> = changed.iter().map(|s| (*s).to_owned()).collect();
            select_affected_test_cmd(&self.0, &changed, cmd)
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    const WORKSPACE_ROOT: &str = "[workspace]\nmembers = [\n  \"crates/*\", # all\n]\n\
         [workspace.dependencies]\nalias = { path = \"crates/core\", package = \"core\" }\n";

    fn workspace() -> Repo {
        Repo::new(&[
            ("Cargo.toml", WORKSPACE_ROOT),
            ("crates/core/Cargo.toml", "[package]\nname = \"core\"\n"),
            (
                "crates/mid/Cargo.toml",
                "[package]\nname = \"mid\"\n[dependencies]\nalias.workspace = true\n",
            ),
            (
                "crates/app/Cargo.toml",
                "[package]\nname = \"app\"\n[dev-dependencies.mid]\npath = \"../mid\"\n",
            ),
            ("crates/lone/Cargo.toml", "[package]\nname = \"lone\"\n"),
        ])
    }

    #[test]
    fn cargo_selects_crate_and_reverse_dependencies() {
        let repo = workspace();
        let core = repo.select(
            &["crates/core/src/lib.rs"],
            "cargo test --locked --all -- --nocapture",
        );
        assert!(core.narrowed, "{}", core.reason);
        assert_eq!(core.targets, ["app", "core", "mid"]);
        assert_eq!(
            core.command,
            "cargo test -p app -p core -p mid --locked -- --nocapture"
        );

        let mid = repo.select(
            &["crates/mid/src/lib.rs"],
            "cargo fmt --check && cargo test --workspace",
        );
        assert_eq!(mid.command, "cargo fmt --check && cargo test -p app -p mid");
    }

    #[test]
    fn cargo_falls_back_when_unsure() {
        let repo = workspace();
        let cmd = "cargo test --all";
        for changed in [
            "Cargo.toml",
            "Cargo.lock",
            "rust-toolchain.toml",
            ".cargo/config.toml",
            "README.md",
        ] {
            let got = repo.select(&["crates/lone/src/lib.rs", changed], cmd);
            assert!(!got.narrowed, "{changed}");
            assert_eq!(got.command, cmd);
        }
        assert!(!repo.select(&[], cmd).narrowed);
        assert!(
            !repo
                .select(&["crates/lone/src/lib.rs"], "cargo test -p lone")
                .narrowed
        );
    }

    #[test]
    fn p1_semantic_sibling_tests_cannot_exclude_transitive_importers() {
        let repo = Repo::new(&[
            ("calc.py", "def total(): return 1"),
            ("test_calc.py", "from calc import total"),
            ("invoice.py", "from calc import total"),
            ("test_invoice.py", "from invoice import total"),
            ("sum.ts", "export const sum = () => 1"),
            ("sum.test.ts", "import { sum } from './sum'"),
            ("invoice.ts", "export { sum } from './sum'"),
            ("invoice.spec.js", "import { sum } from './invoice'"),
        ]);
        for (file, cmd) in [
            ("calc.py", "pytest -q"),
            ("calc.py", "python3 -m unittest discover"),
            ("sum.ts", "npx vitest run"),
            ("sum.ts", "jest --ci"),
        ] {
            let selection = repo.select(&[file], cmd);
            assert!(!selection.narrowed, "{cmd}");
            assert_eq!(selection.command, cmd);
        }
    }

    #[test]
    fn p2_affected_helpers_and_unknowns_keep_the_whole_command() {
        let repo = Repo::new(&[
            ("tests/test_a.py", ""),
            ("tests/helper.py", ""),
            ("tests/a.spec.py", ""),
            ("__tests__/a.test.ts", ""),
            ("__tests__/helper.ts", ""),
            ("__tests__/test_a.js", ""),
            ("a.test.txt", ""),
            ("jest.config.test.ts", ""),
        ]);
        for (cmd, test, other) in [
            ("pytest -q", "tests/test_a.py", "tests/helper.py"),
            ("pytest -q", "tests/test_a.py", "tests/a.spec.py"),
            ("jest --ci", "__tests__/a.test.ts", "__tests__/helper.ts"),
            ("jest --ci", "__tests__/a.test.ts", "__tests__/test_a.js"),
            ("jest --ci", "__tests__/a.test.ts", "a.test.txt"),
            ("jest --ci", "__tests__/a.test.ts", "jest.config.test.ts"),
            ("jest --ci", "__tests__/a.test.ts", "removed.test.ts"),
        ] {
            let got = repo.select(&[test, other], cmd);
            assert!(!got.narrowed, "{other}");
            assert_eq!(got.command, cmd);
            assert!(got.targets.is_empty());
        }
    }

    #[test]
    fn p2_affected_symlinked_test_keeps_full_verification() {
        let repo = Repo::new(&[("helper.py", "value = 1")]);
        std::os::unix::fs::symlink("helper.py", repo.0.join("test_link.py")).unwrap();
        let got = repo.select(&["test_link.py"], "pytest -q");
        assert!(!got.narrowed);
        assert_eq!(got.command, "pytest -q");
        assert!(got.targets.is_empty());
    }

    #[test]
    fn p2_affected_only_code_can_signal_shared_tests() {
        let repo = Repo::new(&[
            ("a_test.py", "# pytest_plugins (\ns = '''__all__ ]'''"),
            ("b.spec.tsx", "/* export [ */ const s = `exports )`;"),
            ("test_plugin.py", "pytest_plugins = ['shared']"),
            ("shared.test.mjs", "export const helper = 1"),
            ("shared.test.cjs", "module.exports = {}"),
            ("broken.spec.js", "it('case', () => {"),
        ]);
        for (file, cmd) in [("a_test.py", "pytest"), ("b.spec.tsx", "npx vitest run")] {
            let got = repo.select(&[file], cmd);
            assert!(got.narrowed, "{}", got.reason);
            assert_eq!(got.command, format!("{cmd} {file}"));
        }
        for (file, cmd) in [
            ("test_plugin.py", "pytest"),
            ("shared.test.mjs", "jest"),
            ("shared.test.cjs", "jest"),
            ("broken.spec.js", "jest"),
        ] {
            let got = repo.select(&[file], cmd);
            assert!(!got.narrowed, "{file}");
            assert_eq!(got.command, cmd);
        }
    }

    #[test]
    fn python_narrows_and_conftest_falls_back() {
        let repo = Repo::new(&[
            ("pkg/calc.py", ""),
            ("tests/test_calc.py", ""),
            ("tests/conftest.py", ""),
        ]);
        let got = repo.select(&["tests/test_calc.py"], "uv run pytest -q tests");
        assert_eq!(got.command, "uv run pytest tests/test_calc.py -q");
        let unit = repo.select(
            &["tests/test_calc.py"],
            "python3 -m unittest discover -s tests -v",
        );
        assert_eq!(unit.command, "python3 -m unittest tests/test_calc.py -v");

        for changed in [
            &["pkg/calc.py", "tests/conftest.py"][..],
            &["pyproject.toml"],
            &["pkg/untested.py"],
        ] {
            let full = repo.select(changed, "pytest -q");
            assert!(!full.narrowed, "{changed:?}");
            assert_eq!(full.command, "pytest -q");
        }
        assert!(!repo.select(&["pkg/calc.py"], "pytest -k slow").narrowed);
    }

    #[test]
    fn js_narrows_and_config_falls_back() {
        let repo = Repo::new(&[("src/sum.ts", ""), ("src/sum.test.ts", "")]);
        let got = repo.select(&["src/sum.test.ts"], "npx vitest run");
        assert_eq!(got.command, "npx vitest run src/sum.test.ts");
        let jest = repo.select(&["src/sum.test.ts"], "jest --ci");
        assert_eq!(jest.command, "jest src/sum.test.ts --ci");
        for changed in ["package.json", "vitest.config.ts", "src/other.ts"] {
            assert!(!repo.select(&[changed], "npx vitest run").narrowed);
        }
    }

    const MID_MANIFEST: &str =
        "[package]\nname = \"mid\"\n[dependencies]\nalias.workspace = true\n";

    #[test]
    fn symlinked_root_manifest_is_not_followed() {
        let outside = Repo::new(&[("Cargo.toml", WORKSPACE_ROOT)]);
        let repo = workspace();
        fs::remove_file(repo.0.join("Cargo.toml")).unwrap();
        std::os::unix::fs::symlink(outside.0.join("Cargo.toml"), repo.0.join("Cargo.toml"))
            .unwrap();
        let cmd = "cargo test --locked --all";
        let got = repo.select(&["crates/core/src/lib.rs"], cmd);
        assert!(!got.narrowed, "{}", got.reason);
        assert_eq!(got.command, cmd);
        assert_eq!(got.reason, "no root Cargo.toml");
    }

    #[test]
    fn symlinked_member_manifest_is_not_followed() {
        let outside = Repo::new(&[("mid.toml", MID_MANIFEST)]);
        let repo = workspace();
        fs::remove_file(repo.0.join("crates/mid/Cargo.toml")).unwrap();
        std::os::unix::fs::symlink(
            outside.0.join("mid.toml"),
            repo.0.join("crates/mid/Cargo.toml"),
        )
        .unwrap();
        let cmd = "cargo test --locked --all";
        let got = repo.select(&["crates/core/src/lib.rs"], cmd);
        assert!(!got.narrowed, "{}", got.reason);
        assert_eq!(got.command, cmd);
        assert_eq!(got.reason, "cannot read manifest of member 'crates/mid'");
    }

    #[test]
    fn symlinked_workspace_with_real_files_still_narrows() {
        // Real manifests narrow the same change; replacing the member's link
        // with a copy of its target narrows it again.
        let repo = workspace();
        let real = repo.select(&["crates/core/src/lib.rs"], "cargo test --locked --all");
        assert!(real.narrowed, "{}", real.reason);
        assert_eq!(real.targets, ["app", "core", "mid"]);

        let outside = Repo::new(&[("mid.toml", MID_MANIFEST)]);
        fs::remove_file(repo.0.join("crates/mid/Cargo.toml")).unwrap();
        std::os::unix::fs::symlink(
            outside.0.join("mid.toml"),
            repo.0.join("crates/mid/Cargo.toml"),
        )
        .unwrap();
        let linked = repo.select(&["crates/core/src/lib.rs"], "cargo test --locked --all");
        assert!(!linked.narrowed, "{}", linked.reason);

        fs::remove_file(repo.0.join("crates/mid/Cargo.toml")).unwrap();
        fs::write(repo.0.join("crates/mid/Cargo.toml"), MID_MANIFEST).unwrap();
        let copied = repo.select(&["crates/core/src/lib.rs"], "cargo test --locked --all");
        assert!(copied.narrowed, "{}", copied.reason);
        assert_eq!(copied.targets, ["app", "core", "mid"]);
    }

    #[test]
    fn memory_enriches_affected_selection_without_dropping_static_safety() {
        let repo = workspace();
        let mem = Repo::new(&[]);
        crate::assist::record_test_sensitivity(
            &mem.0,
            "crates/core/src/lib.rs",
            &[
                "core::tests::boundary".to_owned(),
                "mid::tests::integration".to_owned(),
            ],
            "mutant",
        );
        crate::assist::record_test_sensitivity(
            &mem.0,
            "crates/core/src/lib.rs",
            &["core::tests::boundary".to_owned()],
            "gate_fail",
        );

        // Cargo static narrowing preserves every required crate target and surfaces learned tests.
        let changed = vec!["crates/core/src/lib.rs".to_owned()];
        let cargo = select_affected_test_cmd_with_memory(
            &repo.0,
            &changed,
            "cargo test --locked --all",
            Some(&mem.0),
        );
        assert!(cargo.narrowed, "{}", cargo.reason);
        assert_eq!(cargo.targets, ["app", "core", "mid"]);
        assert_eq!(cargo.command, "cargo test -p app -p core -p mid --locked");
        assert_eq!(
            cargo.learned_tests,
            vec![
                "core::tests::boundary".to_owned(),
                "mid::tests::integration".to_owned(),
            ]
        );

        // Swift and Go keep full commands for safety while surfacing learned sensitive tests.
        crate::assist::record_test_sensitivity(
            &mem.0,
            "Sources/Club.swift",
            &[
                "ClubTests.testScoreboard".to_owned(),
                "ClubTests.testRoof".to_owned(),
            ],
            "mutant",
        );
        let swift = select_affected_test_cmd_with_memory(
            &repo.0,
            &["Sources/Club.swift".to_owned()],
            "swift test",
            Some(&mem.0),
        );
        assert!(!swift.narrowed);
        assert_eq!(swift.command, "swift test");
        assert!(swift.reason.contains("2 learned sensitive tests available"));
        assert_eq!(
            swift.learned_tests,
            vec![
                "ClubTests.testRoof".to_owned(),
                "ClubTests.testScoreboard".to_owned(),
            ]
        );

        let go = select_affected_test_cmd_with_memory(
            &repo.0,
            &["Sources/Club.swift".to_owned()],
            "go test ./...",
            Some(&mem.0),
        );
        assert!(!go.narrowed);
        assert_eq!(go.command, "go test ./...");
        assert!(go.reason.contains("2 learned sensitive tests available"));

        // Without memory_dir or with unsafe paths, learned_tests stays empty.
        let none = select_affected_test_cmd_with_memory(
            &repo.0,
            &changed,
            "cargo test --locked --all",
            None,
        );
        assert!(none.learned_tests.is_empty());
        let bad = select_affected_test_cmd_with_memory(
            &repo.0,
            &["../escape.rs".to_owned()],
            "swift test",
            Some(&mem.0),
        );
        assert!(bad.learned_tests.is_empty());
    }

    #[test]
    fn narrows_cargo_nextest_run_to_affected_crates() {
        let ws = Repo::new(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers = [\"crates/a\", \"crates/b\"]\nresolver = \"2\"\n",
            ),
            (
                "crates/a/Cargo.toml",
                "[package]\nname = \"alpha\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("crates/a/src/lib.rs", "pub fn a() {}\n"),
            (
                "crates/b/Cargo.toml",
                "[package]\nname = \"beta\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            ("crates/b/src/lib.rs", "pub fn b() {}\n"),
        ]);

        let narrowed = select_affected_test_cmd(
            &ws.0,
            &["crates/a/src/lib.rs".to_owned()],
            "cargo nextest run --locked --all-targets",
        );
        assert!(narrowed.narrowed, "{narrowed:?}");
        assert_eq!(
            narrowed.command,
            "cargo nextest run -p alpha --locked --all-targets"
        );

        let fallback = select_affected_test_cmd(
            &ws.0,
            &["Cargo.toml".to_owned()],
            "cargo nextest run --locked --all-targets",
        );
        assert!(!fallback.narrowed);
        assert_eq!(fallback.command, "cargo nextest run --locked --all-targets");
    }
}
