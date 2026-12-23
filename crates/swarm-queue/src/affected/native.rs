//! Optional veto for static affected-test decisions. Tools see a private
//! projection of the checkout without its tool configuration or executables.

use super::{is_shell_safe, load_workspace, select_affected_test_cmd, AffectedSelection};
use crate::json::parse_json;
use crate::process::{gate_command, spawn_in_group, wait_limited, RunContext};
use crate::worker_git::{open_tree, TreeRoot};
use std::collections::BTreeSet;
use std::io::Read;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use swarm_workspace::nofollow::EntryKind;

/// Opt-in gate policy. Only direct Go test edits get a new candidate.
/// The probe must confirm every changed test belongs to the same package.
pub(crate) fn refine(
    ctx: &RunContext,
    repo: &Path,
    changed: &[String],
    base: &str,
    mut selection: AffectedSelection,
) -> AffectedSelection {
    if base == "go test ./..."
        && !changed.is_empty()
        && changed.iter().all(|p| p.ends_with("_test.go"))
    {
        if let Some(parent) =
            Path::new(changed[0].strip_prefix("./").unwrap_or(&changed[0])).parent()
        {
            let pkg = if parent.as_os_str().is_empty() {
                ".".to_owned()
            } else {
                format!("./{}", parent.display())
            };
            selection.command = format!("go test {pkg}");
            selection.targets = vec![pkg];
            selection.narrowed = true;
            selection.reason = "go list confirmed direct test edits in one package".to_owned();
        }
    }
    cross_check(ctx, repo, changed, base, selection)
}

/// Check a previously computed selection, preserving learned hints on fallback.
/// For Go callers supplying a candidate, support `go test ./...` narrowed to
/// one explicit package (`.` or `./dir`) for test-only edits. Never narrow a
/// full selection. Missing tools and unsupported inputs veto narrowing.
pub fn cross_check(
    ctx: &RunContext,
    repo: &Path,
    changed: &[String],
    base: &str,
    mut selection: AffectedSelection,
) -> AffectedSelection {
    if selection.narrowed && verify(ctx, repo, changed, base, &selection) != Some(true) {
        selection.command = base.to_owned();
        selection.targets.clear();
        selection.narrowed = false;
        selection.reason = format!("native check unavailable or disagreed for {base}");
    }
    selection
}

fn verify(
    ctx: &RunContext,
    repo: &Path,
    changed: &[String],
    base: &str,
    s: &AffectedSelection,
) -> Option<bool> {
    let start = Instant::now();
    if ctx.stopped() || changed.is_empty() || changed.len() > 256 || s.targets.is_empty() {
        return None;
    }
    let tree = open_tree(repo).ok()?;
    let files: BTreeSet<_> = changed
        .iter()
        .map(|p| p.strip_prefix("./").unwrap_or(p))
        .collect();
    if files.iter().any(|p| {
        !is_shell_safe(p) || p.split('/').any(|v| matches!(v, "" | "." | "..")) || !tree.is_file(p)
    }) {
        return None;
    }
    let dir = Scratch::new()?;
    let copy = open_tree(&dir.0).ok()?;
    let run = |program: &str, args: &[&str]| probe(ctx, &dir.0, start, program, args);
    if base == "go test ./..." {
        let [target] = s.targets.as_slice() else {
            return None;
        };
        let parent = Path::new(files.first()?).parent()?;
        let pkg = if parent.as_os_str().is_empty() {
            ".".to_owned()
        } else {
            format!("./{}", parent.display())
        };
        if *target != pkg
            || s.command != format!("go test {pkg}")
            || pkg.contains("...")
            || files
                .iter()
                .any(|p| !p.ends_with("_test.go") || Path::new(p).parent() != Some(parent))
        {
            return None;
        }
        project(&tree, &copy, false, start)?;
        if !copy.is_file("go.mod") {
            return None;
        }
        const TESTS: &str = concat!(
            "{{range .TestGoFiles}}{{println .}}{{end}}",
            "{{range .XTestGoFiles}}{{println .}}{{end}}"
        );
        let out = run(
            "go",
            &[
                "list",
                "-mod=readonly",
                "-buildvcs=false",
                "-f",
                TESTS,
                &pkg,
            ],
        )?;
        let listed: BTreeSet<_> = out.lines().collect();
        return Some(
            listed.iter().all(|name| {
                name.ends_with("_test.go") && !name.contains('/') && copy.is_file(parent.join(name))
            }) && files
                .iter()
                .all(|p| listed.contains(p.rsplit('/').next().unwrap_or_default())),
        );
    }
    let expected = select_affected_test_cmd(repo, changed, base);
    if !expected.narrowed || s.command != expected.command || s.targets != expected.targets {
        return None;
    }
    if base.split_whitespace().any(|word| word == "cargo") {
        project(&tree, &copy, true, start)?;
        let out = run(
            "cargo",
            &[
                "metadata",
                "--offline",
                "--no-deps",
                "--format-version",
                "1",
            ],
        )?;
        return cargo_agrees(repo, &dir.0, &out);
    }
    if !files.iter().all(|p| p.ends_with(".py"))
        || files != s.targets.iter().map(String::as_str).collect()
    {
        return None;
    }
    for (i, file) in files.iter().enumerate() {
        let bytes = tree.read(file, 1024 * 1024 / files.len() as u64).ok()?;
        copy.write(format!("{i}.txt"), &bytes, false).ok()?;
    }
    let out = run(
        "uv",
        &[
            "run",
            "--offline",
            "--no-cache",
            "--no-config",
            "--no-project",
            "--no-python-downloads",
            "python",
            "-I",
            "-S",
            "-c",
            AST,
            &files.len().to_string(),
        ],
    )?;
    Some(out == "ok\n")
}

// Parse UTF-8 text, never import modules or evaluate decorators or annotations.
const AST: &str = r#"
import ast, sys
def test(node):
    return isinstance(node, (ast.FunctionDef, ast.AsyncFunctionDef)) and node.name.startswith('test')
for i in range(int(sys.argv[1])):
    with open(str(i)+'.txt', encoding='utf-8-sig') as f:
        body = ast.parse(f.read()).body
    if not any(test(n) or (isinstance(n, ast.ClassDef) and any(map(test, n.body))) for n in body):
        sys.exit(1)
print('ok')
"#;

// Compare the entire local edge set, including renamed and target-specific
// dependencies. Equality implies the same reverse closure for every owner.
fn cargo_agrees(repo: &Path, dir: &Path, out: &str) -> Option<bool> {
    let crates = load_workspace(repo).ok()?;
    let json = parse_json(out).ok()?;
    let packages = json.get("packages")?.as_arr()?;
    let names: BTreeSet<_> = crates.iter().map(|c| c.name.as_str()).collect();
    let mut seen = BTreeSet::new();
    for p in packages {
        let name = p.get("name")?.as_str()?;
        let krate = crates.iter().find(|c| c.name == name)?;
        if !seen.insert(name)
            || !is_shell_safe(name)
            || Path::new(p.get("manifest_path")?.as_str()?)
                != dir.join(&krate.dir).join("Cargo.toml")
        {
            return None;
        }
        let mut deps = BTreeSet::new();
        for d in p.get("dependencies")?.as_arr()? {
            let dep = d.get("name")?.as_str()?;
            if let Some(path) = d.get("path") {
                let local = crates.iter().find(|c| c.name == dep)?;
                if Path::new(path.as_str()?) != dir.join(&local.dir) {
                    return None;
                }
            }
            if names.contains(dep) && dep != name {
                deps.insert(dep.to_owned());
            }
        }
        if deps != krate.deps {
            return Some(false);
        }
    }
    Some(seen == names && seen.len() == crates.len())
}

// Copy all manifests independently of the static parser (it could miss a
// member). Cargo only needs source filenames for target discovery.
fn project(src: &TreeRoot, dst: &TreeRoot, cargo: bool, start: Instant) -> Option<()> {
    let mut dirs = vec![PathBuf::new()];
    let mut budget = 8 * 1024 * 1024;
    let mut entries = 20000usize;
    while let Some(dir) = dirs.pop() {
        for name in src.list_dir(&dir).ok()? {
            entries = entries.checked_sub(1)?;
            if start.elapsed() >= LIMIT {
                return None;
            }
            let name = name.to_str()?;
            if matches!(name, ".git" | "target" | ".venv" | "node_modules") {
                continue;
            }
            let path = dir.join(name);
            let kind = src.entry_kind(&path).ok()?;
            if !cargo && name == "go.work" {
                return None;
            }
            if kind == EntryKind::Dir {
                dirs.push(path);
            } else if kind != EntryKind::File {
                return None;
            } else if cargo && name.ends_with(".rs") {
                dst.write(path, b"", false).ok()?;
            } else if (cargo && name == "Cargo.toml")
                || (!cargo && (name == "go.mod" || name.ends_with(".go")))
            {
                let bytes = src.read(&path, budget).ok()?;
                budget = budget.checked_sub(bytes.len() as u64)?;
                let text = std::str::from_utf8(&bytes).ok()?;
                if cargo {
                    // Reject escaped strings, absolute paths and references
                    // that could make Cargo discover manifests outside scratch.
                    let depth = dir.components().count();
                    if text.contains('\\')
                        || text.contains("\"\"\"")
                        || text.contains("'''")
                        || text.split(['"', '\'']).any(|part| {
                            part.starts_with('/')
                                || part.split('/').filter(|s| *s == "..").count() > depth
                        })
                    {
                        return None;
                    }
                } else if name == "go.mod"
                    && (!dir.as_os_str().is_empty() || text.contains("replace"))
                {
                    return None;
                }
                dst.write(path, &bytes, false).ok()?;
            }
        }
    }
    Some(())
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Option<Self> {
        static ID: AtomicU64 = AtomicU64::new(0);
        let path = std::env::temp_dir().canonicalize().ok()?.join(format!(
            "swarm-native-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::DirBuilder::new().mode(0o700).create(&path).ok()?;
        Some(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const LIMIT: Duration = Duration::from_secs(10);
const MAX: u64 = 2 * 1024 * 1024;

fn probe(
    ctx: &RunContext,
    dir: &Path,
    start: Instant,
    program: &str,
    args: &[&str],
) -> Option<String> {
    let mut cmd = gate_command(ctx, program, dir);
    cmd.args(args)
        .envs([
            ("GOPROXY", "off"),
            ("GONOPROXY", "none"),
            ("GO111MODULE", "on"),
            ("GOSUMDB", "off"),
            ("GOTOOLCHAIN", "local"),
            ("GOENV", "off"),
            ("GOFLAGS", ""),
            ("GOWORK", "off"),
            ("CGO_ENABLED", "0"),
            ("GOVCS", "*:off"),
            ("CARGO_NET_OFFLINE", "true"),
            ("RUSTUP_AUTO_INSTALL", "0"),
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let remaining = LIMIT.checked_sub(start.elapsed())?;
    let mut child = spawn_in_group(&mut cmd).ok()?;
    let stdout = child.stdout.take()?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut out = String::new();
        if matches!(stdout.take(MAX + 1).read_to_string(&mut out), Ok(n) if n as u64 <= MAX) {
            let _ = tx.send(out);
        }
    });
    if !wait_limited(&mut child, Some(remaining), ctx)
        .ok()??
        .success()
        || ctx.stopped()
    {
        return None;
    }
    rx.recv_timeout(LIMIT.checked_sub(start.elapsed())?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(files: &[(&str, &str)]) -> Scratch {
        let dir = Scratch::new().unwrap();
        let tree = open_tree(&dir.0).unwrap();
        for (file, text) in files {
            tree.write(file, text.as_bytes(), false).unwrap();
        }
        dir
    }

    #[test]
    fn p2_native_cargo_checks_real_workspace_and_rejects_missing_edges() {
        let repo = fixture(&[
            (
                "Cargo.toml",
                "[workspace]\nmembers=['a','b','c']\nresolver='2'",
            ),
            ("a/Cargo.toml", "[package]\nname='a'\nversion='0.1.0'"),
            (
                "b/Cargo.toml",
                "[package]\nname='b'\nversion='0.1.0'\n[dependencies]\na={path='../a'}",
            ),
            ("c/Cargo.toml", "[package]\nname='c'\nversion='0.1.0'"),
            ("a/src/lib.rs", ""),
            ("b/src/lib.rs", ""),
            ("c/src/lib.rs", ""),
            (".cargo/config.toml", "invalid configuration"),
            ("a/build.rs", "compile_error!(\"never build\");"),
        ]);
        let ctx = RunContext::isolated(false);
        let files = ["a/src/lib.rs".to_owned()];
        let base = "cargo test --workspace";
        let selected = select_affected_test_cmd(&repo.0, &files, base);
        assert_eq!(selected.targets, ["a", "b"]);
        assert!(cross_check(&ctx, &repo.0, &files, base, selected.clone()).narrowed);
        ctx.set_gate_wrapper(Some(r#"test "$1 $2 $3 $4" = 'cargo metadata --offline --no-deps' || exit 1
printf '{"packages":[{"name":"a","manifest_path":"%s/a/Cargo.toml","dependencies":[]},{"name":"b","manifest_path":"%s/b/Cargo.toml","dependencies":[]},{"name":"c","manifest_path":"%s/c/Cargo.toml","dependencies":[]}]}' "$PWD" "$PWD" "$PWD"; exit 0; #"#));
        let full = cross_check(&ctx, &repo.0, &files, base, selected);
        assert!(!full.narrowed);
        assert_eq!(full.command, base);
        assert!(full.targets.is_empty());
    }

    #[test]
    fn p2_native_python_parses_without_importing() {
        let ctx = RunContext::isolated(false);
        let empty = Scratch::new().unwrap();
        if probe(&ctx, &empty.0, Instant::now(), "uv", &["--version"]).is_none() {
            return;
        }
        let files = ["test_one.py".to_owned()];
        for (source, ok) in [
            ("raise RuntimeError()\ndef test_one(): pass", true),
            ("def test_one() pass", false),
            ("x = 1", false),
        ] {
            let repo = fixture(&[("test_one.py", source), ("ast.py", "raise RuntimeError()")]);
            let selected = select_affected_test_cmd(&repo.0, &files, "pytest");
            assert!(selected.narrowed);
            assert_eq!(
                cross_check(&ctx, &repo.0, &files, "pytest", selected).narrowed,
                ok
            );
        }
    }

    #[test]
    fn p2_native_go_requires_offline_list_and_matching_test() {
        let repo = fixture(&[
            ("go.mod", "module example.org/m\ngo 1.20\n"),
            ("p/x_test.go", "package p"),
        ]);
        let files = ["p/x_test.go".to_owned()];
        let ctx = RunContext::isolated(false);
        let base = "go test ./...";
        let mut s = select_affected_test_cmd(&repo.0, &files, base);
        s.narrowed = true;
        s.command = "go test ./p".into();
        s.targets = vec!["./p".into()];
        let empty = Scratch::new().unwrap();
        if probe(&ctx, &empty.0, Instant::now(), "go", &["version"]).is_some() {
            assert!(cross_check(&ctx, &repo.0, &files, base, s.clone()).narrowed);
        }
        for (output, ok) in [("x_test.go", true), ("other_test.go", false)] {
            ctx.set_gate_wrapper(Some(&format!(r#"test "$1 $2 $3 $GOPROXY $GOSUMDB $GOTOOLCHAIN $GOWORK $CGO_ENABLED" = 'go list -mod=readonly off off local off 0' || exit 1
echo {output}; exit 0; #"#)));
            assert_eq!(
                refine(
                    &ctx,
                    &repo.0,
                    &files,
                    base,
                    select_affected_test_cmd(&repo.0, &files, base)
                )
                .narrowed,
                ok
            );
        }
    }

    #[test]
    fn p2_native_bad_status_excess_output_and_cancellation_veto() {
        let ctx = RunContext::isolated(false);
        let repo = fixture(&[("test_x.py", "def test_x(): pass")]);
        let files = ["test_x.py".to_owned()];
        let selected = select_affected_test_cmd(&repo.0, &files, "pytest");
        for script in ["echo ok; exit 1; #", "head -c 2097153 /dev/zero; exit 0; #"] {
            ctx.set_gate_wrapper(Some(script));
            assert!(probe(&ctx, &repo.0, Instant::now(), "uv", &[]).is_none());
        }
        ctx.set_gate_wrapper(Some("echo ok; exit 0; #"));
        ctx.request_stop();
        assert!(!cross_check(&ctx, &repo.0, &files, "pytest", selected).narrowed);
    }
}
