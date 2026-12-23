//! The runner used when the caller names none: one lookup shared by
//! `swarm goal` and `swarm mcp`, so the two cannot drift apart.

use std::ffi::OsStr;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Skip known checkpoint-only programs. Custom adapters negotiate support
/// over the socket, so their executable names need no registration.
pub(crate) fn may_negotiate_mail(runner: &[String]) -> bool {
    let mut words = runner.iter().map(String::as_str);
    fn basename(word: &str) -> Option<&str> {
        Path::new(word).file_name().and_then(OsStr::to_str)
    }
    let Some(mut program) = words.next().and_then(basename) else {
        return false;
    };
    if program == "env" {
        let Some(inner) = words
            .find(|w| !w.contains('=') && *w != "--")
            .and_then(basename)
        else {
            return false;
        };
        program = inner;
    }
    !matches!(
        program,
        "codex" | "claude" | "gemini" | "sh" | "bash" | "zsh" | "dash" | "ksh" | "ash" | "env"
    ) && !program.starts_with('-')
}

#[test]
fn p2_features_mail_skips_stock_runners_and_clears_inherited_fd() {
    assert!(!may_negotiate_mail(&codex_runner()));
    assert!(!may_negotiate_mail(&claude_runner(
        Path::new("/bin/claude"),
        None,
        &[]
    )));
    assert!(!may_negotiate_mail(&["/bin/sh".into()]));
    assert!(may_negotiate_mail(&["adapter".into(), "codex".into()]));
    let mut cmd = Command::new("claude");
    cmd.env("SWARM_MAIL_FD", "9");
    offer_mail_delivery(&mut cmd, None);
    assert!(cmd
        .get_envs()
        .any(|(name, value)| name == "SWARM_MAIL_FD" && value.is_none()));
}

pub(crate) fn offer_mail_delivery(cmd: &mut Command, adapter: Option<UnixStream>) {
    const ENV: &str = "SWARM_MAIL_FD";
    let Some(adapter) = adapter else {
        cmd.env_remove(ENV);
        return;
    };
    cmd.env(ENV, adapter.as_raw_fd().to_string());
    extern "C" {
        fn fcntl(fd: i32, command: i32, ...) -> i32;
    }
    const F_SETFD: i32 = 2;
    // SAFETY: the closure owns the descriptor. fcntl is async-signal-safe,
    // and clearing close-on-exec here affects only this child.
    unsafe {
        cmd.pre_exec(move || {
            if fcntl(adapter.as_raw_fd(), F_SETFD, 0_i32) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Tools every default Claude Code worker may use, whatever the repository.
/// `Bash(sh .swarm/heavy*)` stays so heavy commands can go through the build
/// broker.
const BASE_TOOLS: &[&str] = &[
    "Read",
    "Edit",
    "Write",
    "Glob",
    "Grep",
    "Bash(python3 *)",
    "Bash(cargo *)",
    "Bash(sh .swarm/land*)",
    "Bash(sh .swarm/heavy*)",
    "Bash(sh .swarm/test*)",
    "Bash(sh .swarm/check*)",
    "Bash(sh .swarm/accept*)",
    "Bash(sh .swarm/note*)",
    "Bash(sh .swarm/notes*)",
    "Bash(sh .swarm/spawn*)",
    "Bash(sh .swarm/blocked-on*)",
    "Bash(./scripts/verify*)",
    "Bash(scripts/verify*)",
    "Bash(swift *)",
    "Bash(xcodebuild *)",
    "Bash(xcrun *)",
    "Bash(git *)",
    "Bash(ls *)",
    "Bash(cat *)",
    "Bash(mkdir *)",
    "Bash(make *)",
];

/// Extra tools for one ecosystem, as named by [`ecosystems`].
fn ecosystem_tools(ecosystem: &str) -> &'static [&'static str] {
    match ecosystem {
        "node" => &[
            "Bash(npm *)",
            "Bash(npx *)",
            "Bash(pnpm *)",
            "Bash(yarn *)",
            "Bash(node *)",
        ],
        "python" => &["Bash(pytest *)", "Bash(uv *)", "Bash(python *)"],
        "go" => &["Bash(go *)"],
        _ => &[],
    }
}

/// The ecosystems of `repo`: the one calibration detects, plus any whose
/// marker file sits at the top level (a Cargo project with a `package.json`
/// is also a Node project).
pub fn ecosystems(repo: &Path) -> Vec<String> {
    let mut found = vec![crate::calibrate::detect_ecosystem(repo)];
    for (marker, ecosystem) in [
        ("package.json", "node"),
        ("pyproject.toml", "python"),
        ("setup.py", "python"),
        ("requirements.txt", "python"),
        ("go.mod", "go"),
    ] {
        if repo.join(marker).is_file() && !found.iter().any(|have| have == ecosystem) {
            found.push(ecosystem.to_owned());
        }
    }
    found
}

/// The `--allowedTools` list of the default Claude Code runner for a
/// repository with these ecosystems. Only the tools of a detected ecosystem
/// are added: each entry lets an unattended worker run that tool in its clone.
pub fn claude_allowed_tools(ecosystems: &[String]) -> Vec<String> {
    let mut tools: Vec<String> = BASE_TOOLS.iter().map(|tool| (*tool).to_owned()).collect();
    for ecosystem in ecosystems {
        for tool in ecosystem_tools(ecosystem) {
            if !tools.iter().any(|have| have == tool) {
                tools.push((*tool).to_owned());
            }
        }
    }
    tools
}

fn format_budget_usd(budget: Option<f64>) -> String {
    budget
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0)
        .to_string()
}

/// The default Claude Code runner argv: headless, edits accepted, and Bash
/// limited to [`claude_allowed_tools`].
pub fn claude_runner(claude: &Path, model: Option<&str>, ecosystems: &[String]) -> Vec<String> {
    claude_runner_with_budget(claude, model, ecosystems, None)
}

/// Like [`claude_runner`], with an optional per-worker USD cap (`--max-budget-usd`).
pub fn claude_runner_with_budget(
    claude: &Path,
    model: Option<&str>,
    ecosystems: &[String],
    max_budget_usd: Option<f64>,
) -> Vec<String> {
    let budget = format_budget_usd(max_budget_usd);
    let mut runner: Vec<String> = [
        "env",
        "DISABLE_AUTOUPDATER=1",
        &claude.display().to_string(),
        "-p",
        "--model",
        model.unwrap_or("sonnet"),
        "--effort",
        "medium",
        "--permission-mode",
        "acceptEdits",
        "--strict-mcp-config",
        "--max-budget-usd",
        &budget,
        "--output-format",
        "json",
        "--allowedTools",
    ]
    .iter()
    .map(|word| (*word).to_owned())
    .collect();
    runner.extend(claude_allowed_tools(ecosystems));
    runner
}

pub(crate) fn allow_claude_mail(runner: &mut Vec<String>, adaptive: bool) {
    let [env, updater, claude, print, ..] = runner.as_slice() else {
        return;
    };
    if env != "env"
        || updater != "DISABLE_AUTOUPDATER=1"
        || Path::new(claude)
            .file_name()
            .is_none_or(|name| name != "claude")
        || print != "-p"
    {
        return;
    }
    if let Some(at) = runner
        .iter()
        .position(|arg| arg == "Bash(sh .swarm/check*)")
    {
        if adaptive {
            runner.insert(at, "Bash(sh .swarm/propose *)".into());
        }
        runner.splice(
            at..at,
            [
                "Bash(sh .swarm/agents)",
                "Bash(sh .swarm/ask *)",
                "Bash(sh .swarm/broadcast *)",
                "Bash(sh .swarm/inbox)",
                "Bash(sh .swarm/reply *)",
                "Bash(sh .swarm/ack *)",
                "Bash(sh .swarm/contract *)",
            ]
            .map(str::to_owned),
        );
    }
}

fn codex_runner() -> Vec<String> {
    [
        "codex",
        "-a",
        "never",
        "exec",
        "--sandbox",
        "workspace-write",
        "-",
    ]
    .iter()
    .map(|word| (*word).to_owned())
    .collect()
}

fn is_executable_file(path: &Path) -> bool {
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

/// The first executable regular file called `program` in the directories of
/// `path` (the value of `PATH`).
pub fn find_on_path(program: &str, path: Option<&OsStr>) -> Option<PathBuf> {
    std::env::split_paths(path?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .map(|dir| dir.join(program))
        .find(|candidate| is_executable_file(candidate))
}

/// Everything the lookup reads from outside, so tests can supply it.
struct Lookup<'a> {
    /// `SWARM_DEFAULT_RUNNER`.
    configured: Option<&'a str>,
    /// `PATH`.
    path: Option<&'a OsStr>,
    /// `HOME`.
    home: Option<&'a Path>,
    /// The repository sets `swarm.codexPath`.
    codex_configured: bool,
    /// Optional per-worker USD budget override for the built-in Claude runner.
    claude_max_budget_usd: Option<f64>,
}

fn resolve(
    lookup: &Lookup<'_>,
    model: Option<&str>,
    ecosystems: &[String],
) -> io::Result<Vec<String>> {
    if let Some(raw) = lookup.configured {
        let parts: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
        if !parts.is_empty() {
            return Ok(parts);
        }
    }
    let installed = |relative: &str| {
        lookup
            .home
            .map(|home| home.join(relative))
            .filter(|candidate| is_executable_file(candidate))
    };
    let claude = find_on_path("claude", lookup.path)
        .or_else(|| installed(".claude/local/claude"))
        .or_else(|| installed(".local/bin/claude"));
    if let Some(claude) = claude {
        return Ok(claude_runner_with_budget(
            &claude,
            model,
            ecosystems,
            lookup.claude_max_budget_usd,
        ));
    }
    if lookup.codex_configured || find_on_path("codex", lookup.path).is_some() {
        return Ok(codex_runner());
    }
    Err(io::Error::other(
        "no default runner found: neither `claude` nor `codex` is on PATH (also looked for ~/.claude/local/claude and ~/.local/bin/claude). Install Claude Code or Codex, set SWARM_DEFAULT_RUNNER to a runner command, or name a runner explicitly",
    ))
}

/// The runner to use when none was given, for work in `repo`.
///
/// `SWARM_DEFAULT_RUNNER` wins. Otherwise Claude Code, found as `claude` on
/// `PATH`, then `~/.claude/local/claude`, then `~/.local/bin/claude`; otherwise
/// Codex, when `codex` is on `PATH` or the repository sets `swarm.codexPath`.
/// With none of these the error names both programs and the variable, rather
/// than returning a command that cannot start.
pub fn default_runner(repo: Option<&Path>, model: Option<&str>) -> io::Result<Vec<String>> {
    let configured = std::env::var("SWARM_DEFAULT_RUNNER").ok();
    let path = std::env::var_os("PATH");
    let home = std::env::var_os("HOME")
        .filter(|home| !home.is_empty())
        .map(PathBuf::from);
    let env_budget = std::env::var("SWARM_CLAUDE_MAX_BUDGET_USD")
        .ok()
        .and_then(|raw| raw.trim().parse::<f64>().ok())
        .filter(|v| v.is_finite() && *v > 0.0);
    let cfg_budget = repo.and_then(|r| {
        crate::config::SwarmConfig::load_for_repo(r)
            .ok()
            .flatten()
            .and_then(|c| c.worker.max_budget_usd)
    });
    let lookup = Lookup {
        configured: configured.as_deref(),
        path: path.as_deref(),
        home: home.as_deref(),
        codex_configured: repo.is_some_and(|repo| crate::process::codex_path(repo).is_some()),
        claude_max_budget_usd: env_budget.or(cfg_budget),
    };
    let ecosystems = repo.map(ecosystems).unwrap_or_default();
    resolve(&lookup, model, &ecosystems)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> Self {
            let dir =
                std::env::temp_dir().join(format!("swarm-runner-{}-{label}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn program(&self, relative: &str, mode: u32) -> PathBuf {
            let path = self.0.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(&path, "#!/bin/sh\n").unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn lookup<'a>(path: &'a OsStr, home: &'a Path) -> Lookup<'a> {
        Lookup {
            configured: None,
            path: Some(path),
            home: Some(home),
            codex_configured: false,
            claude_max_budget_usd: None,
        }
    }

    #[test]
    fn claude_on_path_is_used_before_codex() {
        let tmp = Scratch::new("path");
        let claude = tmp.program("bin/claude", 0o755);
        tmp.program("bin/codex", 0o755);
        let path = tmp.0.join("bin").into_os_string();
        let runner = resolve(&lookup(&path, &tmp.0.join("home")), Some("opus"), &[]).unwrap();
        assert_eq!(runner[2], claude.display().to_string(), "{runner:?}");
        let model = runner.iter().position(|word| word == "--model").unwrap();
        assert_eq!(runner[model + 1], "opus");
    }

    #[test]
    fn a_claude_that_is_not_executable_is_not_taken_from_path() {
        let tmp = Scratch::new("mode");
        tmp.program("bin/claude", 0o644);
        tmp.program("bin/codex", 0o755);
        let path = tmp.0.join("bin").into_os_string();
        tmp.program("home/.local/bin/claude", 0o644);
        let runner = resolve(&lookup(&path, &tmp.0.join("home")), None, &[]).unwrap();
        assert_eq!(runner[0], "codex", "{runner:?}");
    }

    #[test]
    fn claude_is_found_in_either_home_location() {
        for relative in [".claude/local/claude", ".local/bin/claude"] {
            let tmp = Scratch::new("home");
            let claude = tmp.program(&format!("home/{relative}"), 0o755);
            let path = tmp.0.join("empty").into_os_string();
            let runner = resolve(&lookup(&path, &tmp.0.join("home")), None, &[]).unwrap();
            assert_eq!(runner[2], claude.display().to_string(), "{runner:?}");
        }
    }

    #[test]
    fn codex_needs_to_be_on_path_or_configured() {
        let tmp = Scratch::new("codex");
        let path = tmp.0.join("empty").into_os_string();
        let home = tmp.0.join("home");
        let error = resolve(&lookup(&path, &home), None, &[])
            .unwrap_err()
            .to_string();
        for named in ["`claude`", "`codex`", "SWARM_DEFAULT_RUNNER"] {
            assert!(error.contains(named), "{error}");
        }
        let configured = Lookup {
            codex_configured: true,
            ..lookup(&path, &home)
        };
        assert_eq!(resolve(&configured, None, &[]).unwrap()[0], "codex");
    }

    #[test]
    fn the_environment_override_wins() {
        let tmp = Scratch::new("override");
        tmp.program("bin/claude", 0o755);
        let path = tmp.0.join("bin").into_os_string();
        let overridden = Lookup {
            configured: Some("my-runner --flag"),
            ..lookup(&path, &tmp.0)
        };
        assert_eq!(
            resolve(&overridden, None, &[]).unwrap(),
            ["my-runner", "--flag"]
        );
    }

    #[test]
    fn allowed_tools_follow_the_repository_ecosystem() {
        let tmp = Scratch::new("tools");
        fs::write(tmp.0.join("package.json"), "{}\n").unwrap();
        let node = claude_allowed_tools(&ecosystems(&tmp.0));
        for tool in [
            "Bash(npm *)",
            "Bash(node *)",
            "Bash(make *)",
            "Bash(sh .swarm/heavy*)",
        ] {
            assert!(node.iter().any(|have| have == tool), "{tool} in {node:?}");
        }
        assert!(!node.iter().any(|have| have == "Bash(go *)"), "{node:?}");

        // A second ecosystem at the top level is not hidden by the first.
        fs::write(tmp.0.join("Cargo.toml"), "[package]\n").unwrap();
        fs::write(tmp.0.join("go.mod"), "module m\n").unwrap();
        let mixed = claude_allowed_tools(&ecosystems(&tmp.0));
        for tool in ["Bash(npm *)", "Bash(go *)", "Bash(cargo *)"] {
            assert!(mixed.iter().any(|have| have == tool), "{tool} in {mixed:?}");
        }
        assert!(
            !mixed.iter().any(|have| have == "Bash(pytest *)"),
            "{mixed:?}"
        );

        let plain = claude_allowed_tools(&[]);
        assert!(!plain.iter().any(|have| have == "Bash(npm *)"), "{plain:?}");
        for required in [
            "Bash(scripts/verify*)",
            "Bash(./scripts/verify*)",
            "Bash(xcrun *)",
            "Bash(sh .swarm/check*)",
            "Bash(sh .swarm/accept*)",
            "Bash(sh .swarm/note*)",
            "Bash(sh .swarm/notes*)",
        ] {
            assert!(
                plain.iter().any(|have| have == required),
                "missing {required} in {plain:?}"
            );
        }
    }

    #[test]
    fn claude_runner_preserves_budget_precision() {
        for cap in [0.01, 0.006, 0.001, 1.0000000001] {
            let runner = claude_runner_with_budget(Path::new("claude"), None, &[], Some(cap));
            let pos = runner.iter().position(|w| w == "--max-budget-usd").unwrap();
            assert_eq!(runner[pos + 1].parse::<f64>().unwrap(), cap);
        }
    }

    #[test]
    fn claude_runner_respects_custom_max_budget_usd() {
        let tmp = Scratch::new("budget");
        let claude = tmp.program("bin/claude", 0o755);
        let path = tmp.0.join("bin").into_os_string();
        let home = tmp.0.join("home");
        let mut l = lookup(&path, &home);
        l.claude_max_budget_usd = Some(5.0);
        let runner = resolve(&l, Some("sonnet"), &[]).unwrap();
        let pos = runner.iter().position(|w| w == "--max-budget-usd").unwrap();
        assert_eq!(runner[pos + 1], "5");

        l.claude_max_budget_usd = Some(2.5);
        let runner_frac = resolve(&l, None, &[]).unwrap();
        let pos_frac = runner_frac
            .iter()
            .position(|w| w == "--max-budget-usd")
            .unwrap();
        assert_eq!(runner_frac[pos_frac + 1], "2.5");
        let _ = claude;
    }
}
