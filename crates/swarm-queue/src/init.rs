//! Zero-token repository onboarding and optional enhancer CLI auto-detection.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Functional role of an auto-detected local CLI tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToolRole {
    SymbolIndex,
    Search,
    TestRunner,
    AgentRunner,
}

/// One executable tool discovered on `PATH` or standard local install paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetectedTool {
    pub name: String,
    pub path: String,
    pub role: ToolRole,
}

/// Zero-token repository initialization report and starter workflow suggestions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoInitPlan {
    pub ecosystem: String,
    pub free_disk_mb: Option<u64>,
    pub has_swarm_toml: bool,
    pub git_version: Option<String>,
    pub full_test_cmd: Option<String>,
    pub fast_test_cmd: Option<String>,
    pub check_cmd: Option<String>,
    pub detected_runners: Vec<DetectedTool>,
    pub detected_enhancers: Vec<DetectedTool>,
    pub starter_commands: Vec<String>,
    pub warnings: Vec<String>,
}

/// Inspect `repo` using the current process `PATH` and `HOME` environment.
pub fn detect_repo_init(repo: &Path) -> RepoInitPlan {
    detect_repo_init_with_env(
        repo,
        std::env::var("PATH").ok().as_deref(),
        std::env::var_os("HOME").as_deref().map(Path::new),
    )
}

/// Inspect `repo` with explicit `path_env` and `home_dir` for deterministic testing.
pub fn detect_repo_init_with_env(
    repo: &Path,
    path_env: Option<&str>,
    home_dir: Option<&Path>,
) -> RepoInitPlan {
    let exists = |f: &str| repo.join(f).is_file();
    let has_swarm_toml = exists("swarm.toml") || repo.join(".swarm/local.toml").is_file();

    let mut ecosystem = "unknown".to_owned();
    let mut full: Option<String> = None;
    let mut fast: Option<String> = None;
    let mut check: Option<String> = None;

    if exists("Cargo.toml") {
        ecosystem = "cargo".into();
        full = Some("cargo test --locked --all".into());
        check = Some("cargo check --locked --all-targets -q".into());
    } else if exists("pyproject.toml") || exists("pytest.ini") {
        ecosystem = "python".into();
        full = Some(
            if exists("uv.lock") {
                "uv run pytest"
            } else {
                "pytest"
            }
            .into(),
        );
        let pyproject = fs::read_to_string(repo.join("pyproject.toml")).unwrap_or_default();
        if pyproject.contains("testmon") {
            fast = Some("pytest --testmon".into());
        }
        if which(path_env, "ruff").is_some() {
            check = Some("ruff check .".into());
        }
    } else if exists("package.json") {
        ecosystem = "node".into();
        full = Some(
            if exists("pnpm-lock.yaml") {
                "pnpm test"
            } else if exists("yarn.lock") {
                "yarn test"
            } else if exists("bun.lockb") || exists("bun.lock") {
                "bun test"
            } else {
                "npm test"
            }
            .into(),
        );
        if exists("turbo.json") && which(path_env, "turbo").is_some() {
            fast = Some("npx turbo run test --filter=...[HEAD]".into());
        } else if exists("nx.json") && which(path_env, "nx").is_some() {
            fast = Some("npx nx affected -t test".into());
        }
        if exists("tsconfig.json") {
            check = Some("npx tsc --noEmit".into());
        }
    } else if exists("go.mod") {
        ecosystem = "go".into();
        full = Some("go test ./...".into());
        check = Some("go vet ./...".into());
    } else if exists("Package.swift") {
        ecosystem = "swift".into();
        full = Some("swift test".into());
        check = Some("swift build".into());
    } else if exists("Makefile")
        && fs::read_to_string(repo.join("Makefile"))
            .map(|s| s.lines().any(|l| l.starts_with("test:")))
            .unwrap_or(false)
    {
        ecosystem = "make".into();
        full = Some("make test".into());
    } else if has_xcode_project(repo) {
        ecosystem = "xcode".into();
    }

    let mut runners = Vec::new();
    let mut enhancers = Vec::new();
    for name in [
        "claude",
        "codex",
        "ctags",
        "sg",
        "ast-grep",
        "rg",
        "cargo-nextest",
        "pytest",
        "turbo",
        "nx",
        "ruff",
    ] {
        let mut found = which(path_env, name);
        if name == "claude" && found.is_none() {
            found = home_dir
                .map(|h| h.join(".claude/local/claude"))
                .filter(|x| executable(x));
        }
        if let Some(path) = found {
            let role = match name {
                "claude" | "codex" => ToolRole::AgentRunner,
                "ctags" | "sg" | "ast-grep" => ToolRole::SymbolIndex,
                "rg" => ToolRole::Search,
                _ => ToolRole::TestRunner,
            };
            let tool = DetectedTool {
                name: name.into(),
                path: path.to_string_lossy().into_owned(),
                role: role.clone(),
            };
            if role == ToolRole::AgentRunner {
                runners.push(tool);
            } else {
                enhancers.push(tool);
            }
        }
    }

    if ecosystem == "cargo" && enhancers.iter().any(|t| t.name == "cargo-nextest") {
        fast = Some("cargo nextest run --locked --all-targets".into());
    }

    let free_disk_mb = swarm_workspace::disk::volume_free_bytes(repo)
        .ok()
        .map(|b| b / (1024 * 1024));
    let mut warnings = Vec::new();
    if let Some(warning) = low_disk_warning(free_disk_mb) {
        warnings.push(warning);
    }
    let git_version = probe_git_version(repo);
    match git_version.as_deref().and_then(parse_git_version) {
        None if git_version.is_none() => {
            warnings.push("git not found on PATH; Swarmspace requires Git 2.29 or newer.".into());
        }
        Some((major, minor)) if (major, minor) < (2, 29) => {
            warnings.push(format!(
                "git {major}.{minor} is older than required 2.29; upgrade git before running swarms."
            ));
        }
        _ => {}
    }
    if runners.is_empty() {
        warnings.push(
            "No supported agent runner (claude, codex) detected; install Claude Code or Codex, or set SWARM_DEFAULT_RUNNER."
                .into(),
        );
    }

    let mut starter = Vec::new();
    if has_swarm_toml {
        starter.push("swarm goal \"<describe concrete goal>\" . --execute --no-auto-merge".into());
        starter.push("swarm verify .".into());
    } else if let Some(ref c) = full {
        starter.push(format!("swarm calibrate . '{c}'"));
        starter.push(format!(
            "swarm goal \"<describe concrete goal>\" . --execute --no-auto-merge --test '{c}'"
        ));
        starter.push(format!("swarm verify . --test '{c}'"));
    } else {
        starter.push(
            "swarm goal \"<describe concrete goal>\" . --execute --no-auto-merge --test '<test-cmd>'"
                .into(),
        );
        starter.push("swarm verify . --test '<test-cmd>'".into());
    }

    RepoInitPlan {
        ecosystem,
        free_disk_mb,
        has_swarm_toml,
        git_version,
        full_test_cmd: full,
        fast_test_cmd: fast,
        check_cmd: check,
        detected_runners: runners,
        detected_enhancers: enhancers,
        starter_commands: starter,
        warnings,
    }
}

fn low_disk_warning(free_disk_mb: Option<u64>) -> Option<String> {
    let mb = free_disk_mb?;
    (mb < 8 * 1024).then(|| {
        format!(
            "Low free disk space ({:.1} GiB available; Swarmspace recommends at least 8.0 GiB for warm slots).",
            mb as f64 / 1024.0
        )
    })
}

fn has_xcode_project(repo: &Path) -> bool {
    let Ok(entries) = fs::read_dir(repo) else {
        return false;
    };
    entries.flatten().any(|entry| {
        entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.ends_with(".xcodeproj") || n.ends_with(".xcworkspace"))
    })
}

fn probe_git_version(repo: &Path) -> Option<String> {
    let out = crate::process::git_command(repo)
        .arg("--version")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (!text.is_empty()).then_some(text)
}

fn parse_git_version(text: &str) -> Option<(u32, u32)> {
    let version = text.trim().strip_prefix("git version ")?;
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

fn which(path: Option<&str>, name: &str) -> Option<PathBuf> {
    path?
        .split(':')
        .map(|p| Path::new(p).join(name))
        .find(|p| executable(p))
}

fn executable(p: &Path) -> bool {
    fs::metadata(p)
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

impl RepoInitPlan {
    /// Format a human-readable onboarding summary.
    pub fn render_summary(&self) -> String {
        let mut out = format!(
            "Repository ecosystem: {}\nFree disk: {}\nCalibrated config: {}\nGit: {}\nTests: {}\nFast tests: {}\nChecks: {}\nRunners: {}\nEnhancers: {}\nStarter commands:\n{}",
            self.ecosystem,
            self.free_disk_mb.map(|mb| format!("{:.1} GiB", mb as f64 / 1024.0)).unwrap_or_else(|| "unknown".into()),
            if self.has_swarm_toml { "present" } else { "missing" },
            show(&self.git_version),
            show(&self.full_test_cmd),
            show(&self.fast_test_cmd),
            show(&self.check_cmd),
            join_tool_names(&self.detected_runners),
            join_tool_names(&self.detected_enhancers),
            self.starter_commands.join("\n")
        );
        if !self.warnings.is_empty() {
            out.push_str("\nWarnings:\n");
            for warning in &self.warnings {
                out.push_str("- ");
                out.push_str(warning);
                out.push('\n');
            }
        }
        out
    }

    /// Serialize the initialization plan as compact JSON.
    pub fn to_json(&self) -> String {
        let tools = |v: &[DetectedTool]| {
            v.iter()
                .map(|t| {
                    format!(
                        "{{\"name\":\"{}\",\"path\":\"{}\",\"role\":\"{:?}\"}}",
                        crate::json::json_escape(&t.name),
                        crate::json::json_escape(&t.path),
                        t.role
                    )
                })
                .collect::<Vec<_>>()
                .join(",")
        };
        let strings = |v: &[String]| {
            v.iter()
                .map(|s| format!("\"{}\"", crate::json::json_escape(s)))
                .collect::<Vec<_>>()
                .join(",")
        };
        format!(
            "{{\"ecosystem\":\"{}\",\"free_disk_mb\":{},\"has_swarm_toml\":{},\"git_version\":{},\"full_test_cmd\":{},\"fast_test_cmd\":{},\"check_cmd\":{},\"detected_runners\":[{}],\"detected_enhancers\":[{}],\"starter_commands\":[{}],\"warnings\":[{}]}}",
            crate::json::json_escape(&self.ecosystem),
            self.free_disk_mb.map(|n| n.to_string()).unwrap_or_else(|| "null".into()),
            self.has_swarm_toml,
            opt(&self.git_version),
            opt(&self.full_test_cmd),
            opt(&self.fast_test_cmd),
            opt(&self.check_cmd),
            tools(&self.detected_runners),
            tools(&self.detected_enhancers),
            strings(&self.starter_commands),
            strings(&self.warnings),
        )
    }
}

fn join_tool_names(tools: &[DetectedTool]) -> String {
    if tools.is_empty() {
        "none".to_owned()
    } else {
        tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn show(x: &Option<String>) -> &str {
    x.as_deref().unwrap_or("not detected")
}

fn opt(x: &Option<String>) -> String {
    x.as_ref()
        .map(|s| format!("\"{}\"", crate::json::json_escape(s)))
        .unwrap_or_else(|| "null".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn tmp(label: &str) -> PathBuf {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir =
            std::env::temp_dir().join(format!("swarm-init-{}-{id}-{label}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_exe(dir: &Path, name: &str) {
        let p = dir.join(name);
        fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = fs::metadata(&p).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(p, perms).unwrap();
    }

    #[test]
    fn detects_cargo_and_enhancers_with_custom_path() {
        let root = tmp("cargo");
        fs::write(root.join("Cargo.toml"), "[package]\nname=\"demo\"\n").unwrap();
        let bin = root.join("bin");
        fs::create_dir(&bin).unwrap();
        make_exe(&bin, "cargo-nextest");
        make_exe(&bin, "ctags");
        make_exe(&bin, "codex");

        let plan = detect_repo_init_with_env(&root, Some(bin.to_str().unwrap()), None);
        assert_eq!(plan.ecosystem, "cargo");
        assert!(!plan.has_swarm_toml);
        assert!(plan.git_version.is_some());
        assert_eq!(
            plan.full_test_cmd.as_deref(),
            Some("cargo test --locked --all")
        );
        assert_eq!(
            plan.fast_test_cmd.as_deref(),
            Some("cargo nextest run --locked --all-targets")
        );
        assert!(plan.detected_runners.iter().any(|t| t.name == "codex"));
        assert!(plan.detected_enhancers.iter().any(|t| t.name == "ctags"));
        assert!(plan
            .starter_commands
            .iter()
            .any(|c| c.starts_with("swarm calibrate . ")));
        assert!(plan
            .starter_commands
            .iter()
            .any(|c| c.contains("--test 'cargo test --locked --all'")));
        assert!(
            plan.warnings
                .iter()
                .all(|warning| warning.starts_with("Low free disk space (")),
            "{:?}",
            plan.warnings
        );
        assert!(plan.render_summary().contains("cargo"));
        let json = plan.to_json();
        assert!(json.contains("\"ecosystem\":\"cargo\""));
        assert!(json.contains("\"has_swarm_toml\":false"));
        assert!(json.contains("\"warnings\":["));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_calibrated_repo_and_warns_when_no_runner() {
        let root = tmp("calibrated");
        fs::write(root.join("Cargo.toml"), "[package]\nname=\"demo\"\n").unwrap();
        fs::write(root.join("swarm.toml"), "schema_version = 1\n").unwrap();

        let plan = detect_repo_init_with_env(&root, None, None);
        assert!(plan.has_swarm_toml);
        assert!(!plan
            .starter_commands
            .iter()
            .any(|c| c.starts_with("swarm calibrate")));
        assert!(plan
            .starter_commands
            .iter()
            .any(|c| c == "swarm goal \"<describe concrete goal>\" . --execute --no-auto-merge"));
        assert!(plan
            .warnings
            .iter()
            .any(|w| w.contains("No supported agent runner")));
        assert!(plan.to_json().contains("\"has_swarm_toml\":true"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn detects_node_lockfiles_xcode_python_go_swift_make_and_unknown() {
        for (marker, extra, body, expected, expected_test) in [
            ("pyproject.toml", None, "testmon", "python", Some("pytest")),
            (
                "package.json",
                Some("pnpm-lock.yaml"),
                "{}",
                "node",
                Some("pnpm test"),
            ),
            (
                "package.json",
                Some("yarn.lock"),
                "{}",
                "node",
                Some("yarn test"),
            ),
            (
                "package.json",
                Some("bun.lock"),
                "{}",
                "node",
                Some("bun test"),
            ),
            ("package.json", None, "{}", "node", Some("npm test")),
            ("go.mod", None, "module demo\n", "go", Some("go test ./...")),
            ("Package.swift", None, "", "swift", Some("swift test")),
            (
                "Makefile",
                None,
                "test:\n\ttrue\n",
                "make",
                Some("make test"),
            ),
            ("README.md", None, "hi", "unknown", None),
        ] {
            let root = tmp(expected);
            fs::write(root.join(marker), body).unwrap();
            if let Some(lock) = extra {
                fs::write(root.join(lock), "").unwrap();
            }
            let plan = detect_repo_init_with_env(&root, None, None);
            assert_eq!(plan.ecosystem, expected);
            assert_eq!(plan.full_test_cmd.as_deref(), expected_test);
            let _ = fs::remove_dir_all(&root);
        }

        let xcode = tmp("xcode");
        fs::create_dir(xcode.join("Demo.xcodeproj")).unwrap();
        let plan = detect_repo_init_with_env(&xcode, None, None);
        assert_eq!(plan.ecosystem, "xcode");
        let _ = fs::remove_dir_all(&xcode);
    }

    #[test]
    fn reports_free_disk_mb_and_warns_when_below_8_gib() {
        let root = tmp("disk");
        fs::write(root.join("Cargo.toml"), "[package]\nname=\"demo\"\n").unwrap();
        let plan = detect_repo_init_with_env(&root, None, None);
        assert!(plan.free_disk_mb.is_some(), "{plan:?}");
        assert!(plan.render_summary().contains("Free disk:"));
        assert!(plan.to_json().contains("\"free_disk_mb\":"));
        assert!(low_disk_warning(Some(4 * 1024)).is_some_and(|w| w.contains("4.0 GiB")));
        assert!(low_disk_warning(Some(8 * 1024)).is_none());
        assert!(low_disk_warning(None).is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
