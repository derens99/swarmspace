//! Module and package discovery for multi-package repositories.
//!
//! Reads tracked file listings via `git ls-files -z` and manifests strictly
//! through [`crate::worker_git::open_tree`] (never following symlinks).

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;

use crate::intent::is_source;
use crate::json::{parse_json, JsonVal};
use crate::process::read_git;
use crate::toml_lite::{inline_field, quoted_strings, read_toml, RawEntry};
use crate::worker_git::{open_tree, TreeRoot};

const MAX_MANIFEST_BYTES: u64 = 512 * 1024;

/// A logical package, crate, or source module discovered in a repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoModule {
    pub id: String,
    pub kind: &'static str,
    pub root_dir: String,
    pub manifest_path: Option<String>,
    pub files: Vec<String>,
    pub deps: Vec<String>,
}

/// Discover packages/modules and intra-repo dependency edges in `tree`.
pub fn discover_repo_modules(tree: &Path) -> io::Result<Vec<RepoModule>> {
    let listing = read_git(tree, &["ls-files", "-z", "--deduplicate"])?;
    let tracked: Vec<String> = listing
        .split('\0')
        .filter(|s| !s.is_empty() && !s.contains(char::is_control))
        .map(str::to_owned)
        .collect();
    if tracked.is_empty() {
        return Ok(Vec::new());
    }
    let root = open_tree(tree)?;
    let mut modules = Vec::new();

    collect_cargo_modules(&root, &tracked, &mut modules);
    collect_node_modules(&root, &tracked, &mut modules);
    collect_python_modules(&root, &tracked, &mut modules);
    collect_go_modules(&tracked, &mut modules);
    collect_swift_modules(&tracked, &mut modules);

    // Deduplicate overlapping modules by root_dir, preferring explicit manifests.
    let mut by_root: BTreeMap<String, RepoModule> = BTreeMap::new();
    for m in modules {
        if m.files.is_empty() {
            continue;
        }
        match by_root.get(&m.root_dir) {
            Some(existing) if existing.manifest_path.is_some() && m.manifest_path.is_none() => {}
            _ => {
                by_root.insert(m.root_dir.clone(), m);
            }
        }
    }
    let mut out: Vec<RepoModule> = by_root.into_values().collect();

    // Fallback for large single-package repos: partition by top-level src/<dir> or <dir>.
    if out.len() <= 1 {
        let dir_modules = fallback_directory_modules(&tracked);
        if dir_modules.len() >= 2 {
            out = dir_modules;
        }
    }

    out.sort_by(|a, b| a.root_dir.cmp(&b.root_dir).then(a.id.cmp(&b.id)));
    Ok(out)
}

fn dir_of(path: &str) -> String {
    match path.rsplit_once('/') {
        Some((dir, _)) => dir.to_owned(),
        None => String::new(),
    }
}

fn files_under(tracked: &[String], root_dir: &str) -> Vec<String> {
    tracked
        .iter()
        .filter(|f| {
            if root_dir.is_empty() {
                true
            } else {
                f.strip_prefix(root_dir)
                    .is_some_and(|rest| rest.starts_with('/'))
            }
        })
        .cloned()
        .collect()
}

fn cargo_dependency_names(entries: &[RawEntry]) -> Vec<String> {
    // Group fields by section and alias so a path or version cannot add
    // the alias as a second edge when an explicit package name is present.
    let mut deps = BTreeMap::new();
    for e in entries {
        let (section, alias, field) = match e.table.split_once('.') {
            Some((section, alias)) if !alias.contains('.') => {
                (section, alias, Some(e.key.as_str()))
            }
            Some(_) => continue,
            None => match e.key.split_once('.') {
                Some((alias, field)) => (e.table.as_str(), alias, Some(field)),
                None => (e.table.as_str(), e.key.as_str(), None),
            },
        };
        if !matches!(
            section,
            "dependencies" | "dev-dependencies" | "build-dependencies"
        ) {
            continue;
        }
        let name = deps
            .entry((section, alias))
            .or_insert_with(|| alias.to_owned());
        let package = match field {
            None => inline_field(&e.value, "package"),
            Some("package") => quoted_strings(&e.value).into_iter().next(),
            Some(_) => None,
        };
        if let Some(package) = package {
            *name = package;
        }
    }
    deps.into_values().collect()
}

fn collect_cargo_modules(root: &TreeRoot, tracked: &[String], out: &mut Vec<RepoModule>) {
    let manifests: Vec<&String> = tracked
        .iter()
        .filter(|f| *f == "Cargo.toml" || f.ends_with("/Cargo.toml"))
        .collect();
    if manifests.is_empty() {
        return;
    }

    let mut by_dir: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for mpath in &manifests {
        let Ok(bytes) = root.read(mpath.as_str(), MAX_MANIFEST_BYTES) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let (tables, entries) = read_toml(text);
        if !tables.iter().any(|t| t == "package") {
            continue;
        }
        let pkg_name = entries
            .iter()
            .find(|e| e.table == "package" && e.key == "name")
            .and_then(|e| quoted_strings(&e.value).into_iter().next())
            .unwrap_or_else(|| dir_of(mpath));
        if pkg_name.is_empty() {
            continue;
        }
        let raw_deps = cargo_dependency_names(&entries);
        by_dir.insert(dir_of(mpath), (pkg_name, raw_deps));
    }

    let known_names: BTreeSet<String> = by_dir.values().map(|(n, _)| n.clone()).collect();
    let dirs: Vec<String> = by_dir.keys().cloned().collect();
    for (dir, (name, raw_deps)) in by_dir {
        let mpath = if dir.is_empty() {
            "Cargo.toml".to_owned()
        } else {
            format!("{dir}/Cargo.toml")
        };
        // Avoid attributing nested subcrate files to root package.
        let files: Vec<String> = files_under(tracked, &dir)
            .into_iter()
            .filter(|f| {
                !dirs
                    .iter()
                    .any(|other| other != &dir && other.len() > dir.len() && f.starts_with(other))
            })
            .collect();
        let deps: Vec<String> = raw_deps
            .into_iter()
            .filter(|d| d != &name && known_names.contains(d))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        out.push(RepoModule {
            id: name,
            kind: "cargo",
            root_dir: dir,
            manifest_path: Some(mpath),
            files,
            deps,
        });
    }
}

fn collect_node_modules(root: &TreeRoot, tracked: &[String], out: &mut Vec<RepoModule>) {
    let manifests: Vec<&String> = tracked
        .iter()
        .filter(|f| {
            (*f == "package.json" || f.ends_with("/package.json")) && !f.contains("node_modules/")
        })
        .collect();
    if manifests.is_empty() {
        return;
    }

    let mut by_dir: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    for mpath in manifests {
        let Ok(bytes) = root.read(mpath.as_str(), MAX_MANIFEST_BYTES) else {
            continue;
        };
        let Ok(text) = std::str::from_utf8(&bytes) else {
            continue;
        };
        let Ok(val) = parse_json(text) else {
            continue;
        };
        let dir = dir_of(mpath);
        // Skip workspace root container if it declares `"workspaces"` and lives at root.
        if dir.is_empty() && val.get("workspaces").is_some() {
            continue;
        }
        let name = val
            .get("name")
            .and_then(JsonVal::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| {
                if dir.is_empty() {
                    "root".to_owned()
                } else {
                    dir.clone()
                }
            });
        let mut raw_deps = Vec::new();
        for section in ["dependencies", "devDependencies", "peerDependencies"] {
            if let Some(JsonVal::Obj(map)) = val.get(section) {
                for k in map.keys() {
                    raw_deps.push(k.clone());
                }
            }
        }
        by_dir.insert(dir, (name, raw_deps));
    }

    let known_names: BTreeSet<String> = by_dir.values().map(|(n, _)| n.clone()).collect();
    let dirs: Vec<String> = by_dir.keys().cloned().collect();
    for (dir, (name, raw_deps)) in by_dir {
        let mpath = if dir.is_empty() {
            "package.json".to_owned()
        } else {
            format!("{dir}/package.json")
        };
        let files: Vec<String> = files_under(tracked, &dir)
            .into_iter()
            .filter(|f| {
                !dirs
                    .iter()
                    .any(|other| other != &dir && other.len() > dir.len() && f.starts_with(other))
            })
            .collect();
        let deps: Vec<String> = raw_deps
            .into_iter()
            .filter(|d| d != &name && known_names.contains(d))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        out.push(RepoModule {
            id: name,
            kind: "node",
            root_dir: dir,
            manifest_path: Some(mpath),
            files,
            deps,
        });
    }
}

fn collect_python_modules(root: &TreeRoot, tracked: &[String], out: &mut Vec<RepoModule>) {
    let mut pkg_dirs: BTreeSet<String> = BTreeSet::new();
    let mut container_dirs: BTreeSet<String> = BTreeSet::new();
    for f in tracked {
        if f.ends_with("/__init__.py") {
            let d = dir_of(f);
            // Take top-level package dir (e.g. `pkg` or `packages/auth` or `src/pkg`).
            let parts: Vec<&str> = d.split('/').collect();
            let top = if parts.len() >= 2
                && matches!(parts[0], "src" | "packages" | "libs" | "apps" | "services")
            {
                format!("{}/{}", parts[0], parts[1])
            } else {
                parts[0].to_owned()
            };
            if !top.is_empty() && !top.starts_with("tests") {
                pkg_dirs.insert(top);
            }
        } else if f.ends_with("/pyproject.toml") || f.ends_with("/setup.py") {
            let d = dir_of(f);
            if !d.is_empty() {
                pkg_dirs.insert(d);
            }
        } else if f.ends_with(".py") {
            let parts: Vec<&str> = f.split('/').collect();
            if parts.len() >= 3 && matches!(parts[0], "packages" | "services" | "apps" | "libs") {
                container_dirs.insert(format!("{}/{}", parts[0], parts[1]));
            }
        }
    }
    if pkg_dirs.len() < 2 && container_dirs.len() >= 2 {
        pkg_dirs.extend(container_dirs);
    }
    if pkg_dirs.len() < 2 {
        return;
    }

    let pkg_names: BTreeMap<String, String> = pkg_dirs
        .iter()
        .map(|d| {
            let id = d.rsplit('/').next().unwrap_or(d).to_owned();
            (d.clone(), id)
        })
        .collect();
    let known_ids: BTreeSet<String> = pkg_names.values().cloned().collect();

    for (dir, id) in &pkg_names {
        let files = files_under(tracked, dir);
        let mut deps = BTreeSet::new();
        for f in files.iter().filter(|f| f.ends_with(".py")) {
            if let Ok(bytes) = root.read(f.as_str(), 128 * 1024) {
                let text = String::from_utf8_lossy(&bytes);
                for line in text.lines() {
                    let trimmed = line.trim();
                    if let Some(rest) = trimmed
                        .strip_prefix("import ")
                        .or_else(|| trimmed.strip_prefix("from "))
                    {
                        let target = rest
                            .split(|c: char| !c.is_alphanumeric() && c != '_')
                            .next()
                            .unwrap_or("");
                        if target != id && known_ids.contains(target) {
                            deps.insert(target.to_owned());
                        }
                    }
                }
            }
        }
        let manifest_path = tracked
            .iter()
            .find(|f| *f == &format!("{dir}/pyproject.toml"))
            .cloned();
        out.push(RepoModule {
            id: id.clone(),
            kind: "python",
            root_dir: dir.clone(),
            manifest_path,
            files,
            deps: deps.into_iter().collect(),
        });
    }
}

fn collect_go_modules(tracked: &[String], out: &mut Vec<RepoModule>) {
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    for f in tracked {
        if f.ends_with(".go") {
            let d = dir_of(f);
            if !d.is_empty() {
                dirs.insert(d);
            }
        }
    }
    if dirs.len() < 2 {
        return;
    }
    for dir in dirs {
        let id = dir.replace('/', "-");
        let files = files_under(tracked, &dir);
        let manifest_path = tracked
            .iter()
            .find(|f| *f == &format!("{dir}/go.mod"))
            .cloned();
        out.push(RepoModule {
            id,
            kind: "go",
            root_dir: dir,
            manifest_path,
            files,
            deps: Vec::new(),
        });
    }
}

fn collect_swift_modules(tracked: &[String], out: &mut Vec<RepoModule>) {
    if !tracked.iter().any(|f| f == "Package.swift") {
        return;
    }
    let mut targets: BTreeSet<String> = BTreeSet::new();
    for f in tracked {
        if let Some(rest) = f.strip_prefix("Sources/") {
            if let Some((target, _)) = rest.split_once('/') {
                targets.insert(target.to_owned());
            }
        }
    }
    for target in targets {
        let root_dir = format!("Sources/{target}");
        let files = files_under(tracked, &root_dir);
        out.push(RepoModule {
            id: target,
            kind: "swift",
            root_dir,
            manifest_path: Some("Package.swift".to_owned()),
            files,
            deps: Vec::new(),
        });
    }
}

fn fallback_directory_modules(tracked: &[String]) -> Vec<RepoModule> {
    let mut container_dirs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for f in tracked {
        if !is_source(f) {
            continue;
        }
        let parts: Vec<&str> = f.split('/').collect();
        if parts.len() >= 3
            && matches!(
                parts[0],
                "packages" | "crates" | "apps" | "services" | "libs" | "modules"
            )
        {
            container_dirs
                .entry(format!("{}/{}", parts[0], parts[1]))
                .or_default()
                .push(f.clone());
        }
    }
    if container_dirs.len() >= 2 {
        return container_dirs
            .into_iter()
            .filter(|(_, files)| !files.is_empty())
            .map(|(dir, files)| RepoModule {
                id: dir.replace('/', "-"),
                kind: "dir",
                root_dir: dir,
                manifest_path: None,
                files,
                deps: Vec::new(),
            })
            .collect();
    }

    let mut by_dir: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let source_count = tracked.iter().filter(|f| is_source(f)).count();
    if source_count < 10 {
        return Vec::new();
    }
    for f in tracked {
        if !is_source(f) {
            continue;
        }
        let parts: Vec<&str> = f.split('/').collect();
        let key = if parts.len() >= 3 && matches!(parts[0], "src" | "lib" | "app" | "packages") {
            format!("{}/{}", parts[0], parts[1])
        } else if parts.len() >= 2 {
            parts[0].to_owned()
        } else {
            "root".to_owned()
        };
        by_dir.entry(key).or_default().push(f.clone());
    }
    by_dir
        .into_iter()
        .filter(|(k, files)| k != "root" && !files.is_empty())
        .map(|(dir, files)| RepoModule {
            id: dir.replace('/', "-"),
            kind: "dir",
            root_dir: dir,
            manifest_path: None,
            files,
            deps: Vec::new(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_dependency_tables_use_package_names_in_either_field_order() {
        for fields in [
            "package = 'codec'\npath = '../codec'",
            "path = '../codec'\npackage = 'codec'",
        ] {
            let (_, entries) = read_toml(&format!("[dependencies.transport]\n{fields}"));
            assert_eq!(cargo_dependency_names(&entries), ["codec"]);
        }
    }

    #[test]
    fn cargo_aliases_are_scoped_to_the_dependency_section() {
        let (_, entries) = read_toml(
            "[dependencies]\nhelper = '1'\n\
             [dev-dependencies]\nhelper = { package = 'fixtures', path = '../fixtures' }\n\
             [build-dependencies]\nhelper.path = '../generator'\nhelper.package = 'generator'",
        );
        let mut names = cargo_dependency_names(&entries);
        names.sort();
        assert_eq!(names, ["fixtures", "generator", "helper"]);
    }
}
