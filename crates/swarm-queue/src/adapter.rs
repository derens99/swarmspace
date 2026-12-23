//! Repository adapter interface for unfamiliar projects.
//!
//! Reuses [`crate::goal::modules::discover_repo_modules`] to detect packages
//! and exposes consistent capabilities for Python, Rust, and (deferred)
//! JavaScript repositories without assuming Swarmspace's own layout.

use std::io;
use std::path::{Path, PathBuf};

use crate::goal::modules::{discover_repo_modules, RepoModule};
use crate::json::{obj, string, strings, JsonVal as J};
use crate::worker_git;

const MAX_EXPORT_BYTES: u64 = 128 * 1024;
const MAX_EXPORT_CHARS: usize = 4000;

/// Supported or tracked languages for automated reproduction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Language {
    Python,
    Rust,
    JavaScript,
}

impl Language {
    pub fn as_str(self) -> &'static str {
        match self {
            Language::Python => "python",
            Language::Rust => "rust",
            Language::JavaScript => "javascript",
        }
    }

    pub fn from_path(path: &str) -> Option<Self> {
        if path.ends_with(".py") {
            Some(Language::Python)
        } else if path.ends_with(".rs") {
            Some(Language::Rust)
        } else if path.ends_with(".js") || path.ends_with(".mjs") || path.ends_with(".cjs") {
            Some(Language::JavaScript)
        } else {
            None
        }
    }
}

/// How an adapter executes a probe in a disposable checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeMode {
    /// `uv run --offline --no-project --no-config python -I -S -B` (stdlib only).
    PythonStdlib,
    /// Project virtualenv interpreter detected at `.venv/bin/python` or `venv/bin/python`.
    PythonVenv,
    /// `rustc --crate-type=lib src/lib.rs` linked as `subject` (std-only).
    RustStdlib,
    /// `cargo test --offline --locked` for Cargo packages with Cargo.lock.
    RustCargoOffline,
    /// Deferred until Python and Rust adapters are reliable.
    JavaScriptDeferred,
}

impl ProbeMode {
    pub fn as_str(self) -> &'static str {
        match self {
            ProbeMode::PythonStdlib => "python-stdlib",
            ProbeMode::PythonVenv => "python-venv",
            ProbeMode::RustStdlib => "rust-stdlib",
            ProbeMode::RustCargoOffline => "rust-cargo-offline",
            ProbeMode::JavaScriptDeferred => "javascript-deferred",
        }
    }
}

/// Discovered repository adapter capabilities for a language/package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoAdapter {
    pub language: Language,
    pub mode: ProbeMode,
    pub supported: bool,
    pub root_dir: String,
    pub package_name: String,
    pub manifest_path: Option<String>,
    pub import_roots: Vec<String>,
    pub requires_external_deps: bool,
    pub notes: Vec<String>,
}

impl RepoAdapter {
    pub fn to_json(&self) -> J {
        obj([
            ("language", string(self.language.as_str())),
            ("mode", string(self.mode.as_str())),
            ("supported", J::Bool(self.supported)),
            ("root_dir", string(&self.root_dir)),
            ("package_name", string(&self.package_name)),
            (
                "manifest_path",
                self.manifest_path.as_deref().map_or(J::Null, string),
            ),
            ("import_roots", strings(&self.import_roots)),
            (
                "requires_external_deps",
                J::Bool(self.requires_external_deps),
            ),
            ("notes", strings(&self.notes)),
        ])
    }
}

/// Detect repository adapters for all discovered modules in `tree`.
pub fn detect_adapters(tree: &Path) -> io::Result<Vec<RepoAdapter>> {
    let root = worker_git::open_tree(tree)?;
    let modules = discover_repo_modules(tree)?;
    let mut adapters = Vec::new();

    for module in &modules {
        if let Some(adapter) = adapter_for_module(&root, tree, module) {
            adapters.push(adapter);
        }
    }

    // Fallback when module discovery only sees directory partitions or single-file repos.
    if adapters.is_empty() {
        let has_cargo = root.read("Cargo.toml", MAX_EXPORT_BYTES).is_ok();
        let has_lib_rs = root.read("src/lib.rs", MAX_EXPORT_BYTES).is_ok();
        let has_pyproject = root.read("pyproject.toml", MAX_EXPORT_BYTES).is_ok();
        let has_setup_py = root.read("setup.py", MAX_EXPORT_BYTES).is_ok();
        let has_package_json = root.read("package.json", MAX_EXPORT_BYTES).is_ok();

        if has_cargo || has_lib_rs {
            adapters.push(build_rust_adapter(
                &root,
                String::new(),
                "root".to_owned(),
                has_cargo.then(|| "Cargo.toml".to_owned()),
            ));
        }
        if has_pyproject || has_setup_py {
            adapters.push(build_python_adapter(
                &root,
                tree,
                String::new(),
                "root".to_owned(),
                has_pyproject
                    .then(|| "pyproject.toml".to_owned())
                    .or_else(|| has_setup_py.then(|| "setup.py".to_owned())),
            ));
        }
        if has_package_json {
            adapters.push(build_js_adapter(
                String::new(),
                "root".to_owned(),
                Some("package.json".to_owned()),
            ));
        }
    }

    Ok(adapters)
}

/// Select the best adapter for a specific source file path inside `tree`.
pub fn adapter_for_path(tree: &Path, rel_path: &str) -> io::Result<RepoAdapter> {
    let lang = Language::from_path(rel_path).ok_or_else(|| {
        io::Error::other(format!(
            "unsupported source language for {rel_path}; expected .py or .rs"
        ))
    })?;
    let adapters = detect_adapters(tree)?;
    // Prefer the most specific matching root_dir for the target language.
    if let Some(best) = adapters
        .iter()
        .filter(|a| a.language == lang)
        .filter(|a| {
            a.root_dir.is_empty()
                || rel_path
                    .strip_prefix(&a.root_dir)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
        .max_by_key(|a| a.root_dir.len())
    {
        return Ok(best.clone());
    }

    let root = worker_git::open_tree(tree)?;
    Ok(match lang {
        Language::Python => {
            let inferred_root = infer_python_root(tree, rel_path);
            let manifest = ["pyproject.toml", "setup.py"].iter().find_map(|name| {
                let rel = if inferred_root.is_empty() {
                    (*name).to_owned()
                } else {
                    format!("{inferred_root}/{name}")
                };
                root.read(&rel, MAX_EXPORT_BYTES).ok().map(|_| rel)
            });
            let pkg_name = if inferred_root.is_empty() {
                "root".to_owned()
            } else {
                inferred_root
                    .rsplit('/')
                    .next()
                    .unwrap_or(&inferred_root)
                    .to_owned()
            };
            build_python_adapter(&root, tree, inferred_root, pkg_name, manifest)
        }
        Language::Rust => build_rust_adapter(&root, String::new(), "root".into(), None),
        Language::JavaScript => build_js_adapter(String::new(), "root".into(), None),
    })
}

/// Infer the enclosing package root for a single-package or nested Python file
/// when multi-package module discovery yields no match.
fn infer_python_root(tree: &Path, rel_path: &str) -> String {
    let mut dir = rel_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    loop {
        // If this ancestor directory is named `src`, its parent is the package root
        // (so `build_python_adapter` adds `<parent>/src` and `<parent>` to `import_roots`).
        if let Some((parent, leaf)) = dir.rsplit_once('/') {
            if leaf == "src" {
                return parent.to_owned();
            }
        } else if dir == "src" {
            return String::new();
        }
        if !dir.is_empty()
            && (tree.join(dir).join("pyproject.toml").is_file()
                || tree.join(dir).join("setup.py").is_file())
        {
            return dir.to_owned();
        }
        if dir.is_empty() {
            break;
        }
        dir = dir.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    }
    String::new()
}

/// Locate a Python virtualenv executable inside `tree` (never following symlinks out of bounds).
pub fn python_venv_bin(tree: &Path) -> Option<PathBuf> {
    for rel in [".venv/bin/python", "venv/bin/python"] {
        let candidate = tree.join(rel);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Find the Rust crate root directory containing `src/lib.rs` for `rel_path`.
pub fn rust_lib_path(tree: &Path, rel_path: &str) -> Option<String> {
    let root = worker_git::open_tree(tree).ok()?;
    let mut dir = rel_path.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    loop {
        let candidate = if dir.is_empty() {
            "src/lib.rs".to_owned()
        } else {
            format!("{dir}/src/lib.rs")
        };
        if root.read(&candidate, MAX_EXPORT_BYTES).is_ok() {
            return Some(candidate);
        }
        if dir.is_empty() {
            break;
        }
        dir = dir.rsplit_once('/').map(|(d, _)| d).unwrap_or("");
    }
    None
}

/// Extract public export declarations from a Rust `src/lib.rs` file so
/// investigators and reviewers know the actual reachable crate API.
pub fn extract_rust_exports(source: &str) -> String {
    let mut exports = Vec::new();
    let mut total = 0usize;
    let mut in_pub_use = false;

    for (idx, line) in source.lines().enumerate() {
        let trimmed = line.trim_start();
        let is_export = trimmed.starts_with("pub ")
            || trimmed.starts_with("pub(")
            || trimmed.starts_with("#[macro_export]");
        if is_export || in_pub_use {
            let entry = format!("{}: {line}", idx + 1);
            if total + entry.len() + 1 > MAX_EXPORT_CHARS {
                exports.push("... (exports truncated)".to_owned());
                break;
            }
            total += entry.len() + 1;
            exports.push(entry);
            in_pub_use = (trimmed.starts_with("pub use ") || in_pub_use) && !trimmed.contains(';');
        }
    }

    if exports.is_empty() {
        source.chars().take(MAX_EXPORT_CHARS).collect()
    } else {
        exports.join("\n")
    }
}

/// Read the bounded public-export excerpt for a Rust crate's `src/lib.rs`.
pub fn rust_exports_excerpt(tree: &Path, rel_path: &str) -> Option<(String, String)> {
    let lib_path = rust_lib_path(tree, rel_path)?;
    let root = worker_git::open_tree(tree).ok()?;
    let bytes = root.read(&lib_path, MAX_EXPORT_BYTES).ok()?;
    let source = String::from_utf8(bytes).ok()?;
    Some((lib_path, extract_rust_exports(&source)))
}

fn adapter_for_module(
    root: &worker_git::TreeRoot,
    tree: &Path,
    module: &RepoModule,
) -> Option<RepoAdapter> {
    match module.kind {
        "cargo" => Some(build_rust_adapter(
            root,
            module.root_dir.clone(),
            module.id.clone(),
            module.manifest_path.clone(),
        )),
        "python" => Some(build_python_adapter(
            root,
            tree,
            module.root_dir.clone(),
            module.id.clone(),
            module.manifest_path.clone(),
        )),
        "node" => Some(build_js_adapter(
            module.root_dir.clone(),
            module.id.clone(),
            module.manifest_path.clone(),
        )),
        _ => {
            if module.files.iter().any(|f| f.ends_with(".py")) {
                Some(build_python_adapter(
                    root,
                    tree,
                    module.root_dir.clone(),
                    module.id.clone(),
                    module.manifest_path.clone(),
                ))
            } else if module.files.iter().any(|f| f.ends_with(".rs")) {
                Some(build_rust_adapter(
                    root,
                    module.root_dir.clone(),
                    module.id.clone(),
                    module.manifest_path.clone(),
                ))
            } else {
                None
            }
        }
    }
}

fn build_python_adapter(
    root: &worker_git::TreeRoot,
    tree: &Path,
    root_dir: String,
    package_name: String,
    manifest_path: Option<String>,
) -> RepoAdapter {
    let mut import_roots = Vec::new();
    let src_rel = if root_dir.is_empty() {
        "src".to_owned()
    } else {
        format!("{root_dir}/src")
    };
    if tree.join(&src_rel).is_dir() {
        import_roots.push(src_rel);
    }
    import_roots.push(if root_dir.is_empty() {
        ".".to_owned()
    } else {
        root_dir.clone()
    });

    let has_venv = python_venv_bin(tree).is_some();
    let requires_external_deps = detect_python_external_deps(root, manifest_path.as_deref());
    let has_requirements_txt = root.read("requirements.txt", MAX_EXPORT_BYTES).is_ok();
    let mut notes = Vec::new();
    let (mode, supported) = if has_venv {
        notes.push(
            "Virtualenv detected, but virtualenv probe execution is not implemented yet; only stdlib offline uv probes are supported."
                .to_owned(),
        );
        (ProbeMode::PythonVenv, false)
    } else if requires_external_deps {
        notes.push(
            "Manifest declares runtime dependencies under [project].dependencies; stdlib-only offline uv probe cannot resolve external imports."
                .to_owned(),
        );
        (ProbeMode::PythonStdlib, false)
    } else {
        if has_requirements_txt {
            notes.push(
                "requirements.txt present (often dev/test tools); runtime imports are checked during offline probe execution."
                    .to_owned(),
            );
        }
        notes.push("Using offline uv stdlib-only Python probe.".to_owned());
        (ProbeMode::PythonStdlib, true)
    };

    RepoAdapter {
        language: Language::Python,
        mode,
        supported,
        root_dir,
        package_name,
        manifest_path,
        import_roots,
        requires_external_deps,
        notes,
    }
}

fn detect_python_external_deps(root: &worker_git::TreeRoot, manifest: Option<&str>) -> bool {
    // Only treat declared runtime dependencies in `[project].dependencies` as
    // requiring third-party packages. Bare `requirements.txt` and optional/dev
    // dependency groups often list test tools (e.g. pytest, flake8) rather than
    // runtime requirements (as in python-dotenv).
    let Some(path) = manifest else {
        return false;
    };
    if !path.ends_with("pyproject.toml") {
        return false;
    }
    let Ok(bytes) = root.read(path, MAX_EXPORT_BYTES) else {
        return false;
    };
    let Ok(text) = std::str::from_utf8(&bytes) else {
        return false;
    };
    let mut in_project = false;
    let mut in_deps = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let section = trimmed[1..trimmed.len() - 1].trim();
            in_project = section == "project";
            in_deps = false;
            continue;
        }
        if !in_project {
            continue;
        }
        if in_deps {
            if trimmed.starts_with(']') {
                in_deps = false;
            } else {
                return true;
            }
        } else if let Some((lhs, rhs)) = trimmed.split_once('=') {
            if lhs.trim() == "dependencies" {
                let rhs = rhs.trim();
                if rhs == "[]" {
                    continue;
                }
                if rhs == "[" {
                    in_deps = true;
                } else if rhs.contains('"') || rhs.contains('\'') {
                    return true;
                }
            }
        }
    }
    false
}

fn build_rust_adapter(
    root: &worker_git::TreeRoot,
    root_dir: String,
    package_name: String,
    manifest_path: Option<String>,
) -> RepoAdapter {
    let cargo_path = if root_dir.is_empty() {
        "Cargo.toml".to_owned()
    } else {
        format!("{root_dir}/Cargo.toml")
    };
    let lib_path = if root_dir.is_empty() {
        "src/lib.rs".to_owned()
    } else {
        format!("{root_dir}/src/lib.rs")
    };
    let has_lib = root.read(&lib_path, MAX_EXPORT_BYTES).is_ok();
    let has_lock = root.read("Cargo.lock", MAX_EXPORT_BYTES).is_ok()
        || (!root_dir.is_empty()
            && root
                .read(format!("{root_dir}/Cargo.lock"), MAX_EXPORT_BYTES)
                .is_ok());

    let requires_external_deps = root
        .read(&cargo_path, MAX_EXPORT_BYTES)
        .ok()
        .and_then(|b| String::from_utf8(b).ok())
        .is_some_and(|text| cargo_has_dependencies(&text));

    let mut notes = Vec::new();
    let (mode, supported) = if requires_external_deps && has_lock {
        notes.push(
            "Cargo.toml declares dependencies; offline Cargo probe execution is not implemented yet (only std-only src/lib.rs crates are supported)."
                .to_owned(),
        );
        (ProbeMode::RustCargoOffline, false)
    } else if requires_external_deps {
        notes.push(
            "Cargo.toml declares dependencies without Cargo.lock; offline probe is unsupported."
                .to_owned(),
        );
        (ProbeMode::RustCargoOffline, false)
    } else if has_lib {
        notes.push(
            "Std-only Rust library; compiles src/lib.rs relative to the crate root as 'subject'."
                .to_owned(),
        );
        (ProbeMode::RustStdlib, true)
    } else {
        notes.push("No src/lib.rs found; Rust stdlib probe requires a library target.".to_owned());
        (ProbeMode::RustStdlib, false)
    };

    let import_roots = if root_dir.is_empty() {
        vec!["src".to_owned()]
    } else {
        vec![format!("{root_dir}/src")]
    };

    RepoAdapter {
        language: Language::Rust,
        mode,
        supported,
        root_dir,
        package_name,
        manifest_path,
        import_roots,
        requires_external_deps,
        notes,
    }
}

fn cargo_has_dependencies(toml: &str) -> bool {
    let mut in_deps = false;
    for line in toml.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            let section = &trimmed[1..trimmed.len() - 1].trim();
            in_deps = *section == "dependencies" || section.starts_with("dependencies.");
            continue;
        }
        if in_deps && trimmed.contains('=') {
            return true;
        }
    }
    false
}

fn build_js_adapter(
    root_dir: String,
    package_name: String,
    manifest_path: Option<String>,
) -> RepoAdapter {
    RepoAdapter {
        language: Language::JavaScript,
        mode: ProbeMode::JavaScriptDeferred,
        supported: false,
        root_dir: root_dir.clone(),
        package_name,
        manifest_path,
        import_roots: vec![if root_dir.is_empty() {
            ".".to_owned()
        } else {
            root_dir
        }],
        requires_external_deps: false,
        notes: vec![
            "JavaScript adapter is deferred until Rust and Python adapters are proven reliable."
                .to_owned(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mutation::DetachedCheckoutGuard;
    use crate::process::git;

    #[test]
    fn extracts_public_rust_exports_including_multiline_pub_use() {
        let src = r#"
mod duration;
mod wrapper;

pub use duration::{
    parse_duration,
    Error,
};
pub fn helper() {}
fn private_helper() {}
pub struct Config {
    secret: u32,
}
"#;
        let exports = extract_rust_exports(src);
        assert!(exports.contains("pub use duration::{"));
        assert!(exports.contains("parse_duration,"));
        assert!(exports.contains("Error,"));
        assert!(exports.contains("pub fn helper() {}"));
        assert!(exports.contains("pub struct Config {"));
        assert!(!exports.contains("mod duration;"));
        assert!(!exports.contains("fn private_helper()"));
    }

    #[test]
    fn detects_std_only_rust_and_python_adapters_and_defers_js() {
        let dir = DetachedCheckoutGuard::new("adapter-detect").unwrap();
        let repo = dir.directory().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet"]).unwrap();
        worker_git::write_tree_file(
            &repo,
            "Cargo.toml",
            b"[package]\nname = \"demo\"\nversion = \"0.1.0\"\n",
            false,
        )
        .unwrap();
        worker_git::write_tree_file(
            &repo,
            "src/lib.rs",
            b"mod inner;\npub use inner::parse;\n",
            false,
        )
        .unwrap();
        worker_git::write_tree_file(&repo, "src/inner.rs", b"pub fn parse() {}\n", false).unwrap();
        worker_git::write_tree_file(&repo, "app.py", b"def run(): return 1\n", false).unwrap();
        worker_git::write_tree_file(&repo, "package.json", b"{\"name\":\"web\"}\n", false).unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["commit", "-qm", "init"]).unwrap();

        let rust = adapter_for_path(&repo, "src/inner.rs").unwrap();
        assert_eq!(rust.language, Language::Rust);
        assert_eq!(rust.mode, ProbeMode::RustStdlib);
        assert!(rust.supported);
        assert!(!rust.requires_external_deps);

        let (lib_path, exports) = rust_exports_excerpt(&repo, "src/inner.rs").unwrap();
        assert_eq!(lib_path, "src/lib.rs");
        assert!(exports.contains("pub use inner::parse;"));

        let py = adapter_for_path(&repo, "app.py").unwrap();
        assert_eq!(py.language, Language::Python);
        assert_eq!(py.mode, ProbeMode::PythonStdlib);
        assert!(py.supported);

        let js = adapter_for_path(&repo, "index.js").unwrap();
        assert_eq!(js.language, Language::JavaScript);
        assert!(!js.supported);
        assert_eq!(js.mode, ProbeMode::JavaScriptDeferred);
    }

    #[test]
    fn detects_cargo_dependencies_without_lock_as_unsupported_offline() {
        let dir = DetachedCheckoutGuard::new("adapter-deps").unwrap();
        let repo = dir.directory().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet"]).unwrap();
        worker_git::write_tree_file(
            &repo,
            "Cargo.toml",
            b"[package]\nname = \"ext\"\nversion = \"0.1.0\"\n[dependencies]\nserde = \"1\"\n",
            false,
        )
        .unwrap();
        worker_git::write_tree_file(&repo, "src/lib.rs", b"pub fn f() {}\n", false).unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["commit", "-qm", "init"]).unwrap();

        let rust = adapter_for_path(&repo, "src/lib.rs").unwrap();
        assert!(rust.requires_external_deps);
        assert_eq!(rust.mode, ProbeMode::RustCargoOffline);
        assert!(!rust.supported);
    }

    #[test]
    fn detects_python_external_dependencies() {
        let dir = DetachedCheckoutGuard::new("adapter-pydeps").unwrap();
        let repo = dir.directory().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet"]).unwrap();
        worker_git::write_tree_file(
            &repo,
            "pyproject.toml",
            b"[project]\nname = \"demo\"\ndependencies = [\"requests>=2\"]\n",
            false,
        )
        .unwrap();
        worker_git::write_tree_file(&repo, "src/demo.py", b"x = 1\n", false).unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["commit", "-qm", "init"]).unwrap();

        let py = adapter_for_path(&repo, "src/demo.py").unwrap();
        assert!(py.requires_external_deps);
        assert!(!py.supported);
    }

    #[test]
    fn requirements_txt_alone_does_not_mark_python_repo_unsupported() {
        let dir = DetachedCheckoutGuard::new("adapter-reqtxt").unwrap();
        let repo = dir.directory().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet"]).unwrap();
        worker_git::write_tree_file(&repo, "requirements.txt", b"pytest>=7\nflake8>=6\n", false)
            .unwrap();
        worker_git::write_tree_file(&repo, "src/dotenv/main.py", b"x = 1\n", false).unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["commit", "-qm", "init"]).unwrap();

        let py = adapter_for_path(&repo, "src/dotenv/main.py").unwrap();
        assert!(!py.requires_external_deps);
        assert!(py.supported);
        assert!(py.notes.iter().any(|n| n.contains("requirements.txt")));
    }
}
