//! Private-function probes run inside the already sandboxed goal suite.
//! No investigator selects the test executable or passes shell arguments.
use super::schema::*;
use std::env;
use std::io::{Error, Result};
use std::path::Path;
use std::process::{Command, Output};
use swarm_exec::{process::gate_command, worker_git};
use swarm_queue::json::{field, obj, parse_json, string, JsonVal as J};
use swarm_queue::process::RunContext;

fn production(name: &str) -> bool {
    if name.len() > 220
        || name.split('/').any(|part| {
            part.is_empty()
                || part.starts_with('.')
                || part == "tests"
                || (part.starts_with("test_") && part.ends_with(".py"))
                || part == "tests.rs"
                || part.contains("fixture")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b))
        })
    {
        return false;
    }
    let extension = name.rsplit('.').next().unwrap_or("");
    let components: Vec<_> = name.split('/').collect();
    match components.as_slice() {
        ["crates", pkg, "src", ..] => {
            pkg.starts_with("swarm-") && matches!(extension, "rs" | "js" | "css" | "html" | "json")
        }
        ["bench", area, ..] => {
            *area != "results" && matches!(extension, "py" | "js" | "html" | "sh")
        }
        ["plugins", ..] => {
            !name.contains("/dist/")
                && matches!(
                    extension,
                    "js" | "html" | "json" | "toml" | "sh" | "md" | "mjs"
                )
        }
        ["scripts", _] => {
            extension == "sh"
                && !matches!(
                    name,
                    "scripts/discover-repo.sh" | "scripts/gate-sandbox.sh" | "scripts/verify.sh"
                )
        }
        _ => false,
    }
}
/// One malformed investigator response must not discard the other reports.
pub(super) fn proposal(raw: &str) -> Result<Option<J>> {
    let rows = parse_json(raw).map_err(Error::other)?;
    match array(&rows)? {
        [] => Ok(None),
        [f] => {
            validate(f)?;
            Ok(Some(f.clone()))
        }
        _ => Err(Error::other("more than one finding per investigator")),
    }
}

pub(super) fn validate(f: &J) -> Result<()> {
    keys(
        f,
        &[
            "title", "reason", "impact", "paths", "kind", "target", "failure", "control",
        ],
    )?;
    for key in ["title", "reason"] {
        let s = field(f, key);
        require(
            !s.trim().is_empty() && s.len() <= 1500 && !s.chars().any(char::is_control),
            "invalid title or evidence",
        )?;
    }
    require(
        matches!(field(f, "impact"), "high" | "medium" | "low"),
        "invalid impact",
    )?;
    let paths = list(f, "paths")?;
    let target = field(f, "target");
    require(
        (1..=2).contains(&paths.len())
            && paths.contains(&target)
            && paths.iter().all(|p| production(p))
            && (paths.len() == 1 || paths[0] != paths[1]),
        "invalid source paths",
    )?;
    let kind = field(f, "kind");
    require(
        match kind {
            "rust" => target.ends_with(".rs"),
            "python" => !target.ends_with(".rs"),
            "javascript" => {
                target.ends_with(".js") || target.ends_with(".html") || target.ends_with(".mjs")
            }
            _ => false,
        },
        "unsupported probe kind or target",
    )?;
    require(
        field(f, "failure").trim() != field(f, "control").trim(),
        "identical cases",
    )?;
    for key in ["failure", "control"] {
        let body = field(f, key);
        require(
            body.len() <= 3000 && !body.contains('\0'),
            &format!("invalid {key} body (expected at most 3000 bytes without NUL)"),
        )?;
        // A Rust scanner probe may itself contain Rust source in a string.
        let masked;
        let code = if kind == "rust" {
            masked = swarm_queue::syntax::mask_non_code(body, target);
            require(
                swarm_queue::syntax::balanced(&masked),
                &format!("unbalanced Rust delimiters in {key}"),
            )?;
            masked.as_str()
        } else {
            body
        };
        let assertion = if kind == "rust" {
            code.match_indices('!').any(|(i, _)| {
                matches!(
                    code[..i]
                        .trim_end()
                        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                        .next(),
                    Some("assert" | "assert_eq" | "assert_ne")
                )
            })
        } else {
            code.contains("assert")
        };
        require(assertion, &format!("missing assertion in {key}"))?;
        // Reject common mistakes early. This is not the isolation boundary.
        for token in [
            "unsafe ",
            "Command::",
            "std::process",
            "include!",
            "include_str!",
            "include_bytes!",
            "#[",
            "env!",
            "std::env::var",
            "subprocess",
            "os.system",
            "os.environ",
            "child_process",
            "process.env",
            "eval(",
            "exec(",
            "http://",
            "https://",
        ] {
            require(!code.contains(token), &format!("unsupported token {token}"))?;
        }
    }
    Ok(())
}

fn command(program: &str) -> Command {
    let mut cmd = gate_command(&RunContext::isolated(true), program, Path::new("."));
    cmd.env_clear();
    for key in [
        "HOME",
        "PATH",
        "RUSTUP_HOME",
        "CARGO_HOME",
        "TMPDIR",
        "TEMP",
        "TMP",
        "SDKROOT",
        "DEVELOPER_DIR",
        "RUSTUP_TOOLCHAIN",
        "LANG",
    ] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("SWARM_HOME", env::temp_dir().join("probe-home"))
        .env("CARGO_PROFILE_TEST_DEBUG", "0")
        .env("CARGO_INCREMENTAL", "0")
        .env("UV_CACHE_DIR", env::temp_dir().join("uv-cache"));
    cmd
}

pub(super) fn rust_result(out: &Output) -> Result<[bool; 2]> {
    let text = String::from_utf8_lossy(&out.stdout);
    let mut pair = [false; 2];
    for (ok, name) in pair.iter_mut().zip(["failure", "control"]) {
        let suffix = format!("swarm_discovery_probe::{name} ... ");
        let rows: Vec<_> = text
            .lines()
            .filter_map(|l| l.strip_prefix("test "))
            .filter_map(|l| l.split_once(&suffix))
            .filter(|(prefix, _)| prefix.is_empty() || prefix.ends_with("::"))
            .map(|(_, v)| v)
            .collect();
        *ok = match rows.as_slice() {
            ["ok"] => true,
            ["FAILED"] => false,
            _ => {
                return Err(Error::other(format!(
                    "missing or duplicate Rust test result for {name}: {}",
                    String::from_utf8_lossy(&out.stderr)
                        .chars()
                        .take(1024)
                        .collect::<String>()
                )))
            }
        };
    }
    require(
        out.status.code() == Some(if pair == [true, true] { 0 } else { 101 }),
        "unexpected cargo test status",
    )?;
    Ok(pair)
}

fn rust(f: &J) -> Result<[bool; 2]> {
    let target = field(f, "target");
    let pkg = target.split('/').nth(1).unwrap();
    let tree = worker_git::open_tree(Path::new("."))?;
    let original = tree.read(target, 2 << 20)?;
    let mut bytes = original.clone();
    bytes.extend_from_slice(format!("\n#[cfg(test)] mod swarm_discovery_probe {{\n#[allow(unused_imports)] use super::*;\n#[test] fn failure() {{\n{}\n}}\n#[test] fn control() {{\n{}\n}}\n}}\n",field(f,"failure"),field(f,"control")).as_bytes());
    tree.write(target, &bytes, false)?;
    let result = (|| {
        let mut first = None;
        for _ in 0..2 {
            let mut cargo = command("cargo");
            cargo.args([
                "test",
                "--offline",
                "--locked",
                "--target-dir",
                "target",
                "-p",
                pkg,
            ]);
            if pkg == "swarm-cli" {
                cargo.args(["--bin", "swarm"]);
            } else {
                cargo.arg("--lib");
            }
            let out = cargo
                .args([
                    "swarm_discovery_probe::",
                    "--",
                    "--test-threads=1",
                    "--color",
                    "never",
                ])
                .output()?;
            let pair = rust_result(&out)?;
            require(
                first.is_none_or(|earlier| earlier == pair),
                "unstable Rust test outcomes",
            )?;
            first = Some(pair);
        }
        Ok(first.unwrap())
    })();
    tree.write(target, &original, false)?;
    result
}

fn script(f: &J, key: &str) -> Result<bool> {
    let body = field(f, key);
    let python = field(f, "kind") == "python";
    let out = if python {
        let parent = Path::new(field(f, "target")).parent().unwrap().display();
        let code = format!("import sys\nsys.path.insert(0,'{parent}')\n{body}\n");
        command("uv")
            .args([
                "run",
                "--offline",
                "--no-project",
                "python",
                "-B",
                "-c",
                &code,
            ])
            .output()?
    } else {
        let code = format!("const assert=require('node:assert/strict');\n{body}\n");
        command("node").args(["-e", &code]).output()?
    };
    script_result(&out, python)
}

pub(super) fn script_result(out: &Output, python: bool) -> Result<bool> {
    let stderr = String::from_utf8_lossy(&out.stderr);
    // A syntax error can echo source text that mentions AssertionError.
    let assertion = stderr.lines().any(|line| {
        if python {
            line == "AssertionError" || line.starts_with("AssertionError:")
        } else {
            line.starts_with("AssertionError [ERR_ASSERTION]")
        }
    });
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) if assertion => Ok(false),
        _ => Err(Error::other(format!(
            "probe error: {}",
            stderr.chars().take(1024).collect::<String>()
        ))),
    }
}

fn observe(f: &J) -> Result<[bool; 2]> {
    validate(f)?;
    if field(f, "kind") == "rust" {
        return rust(f);
    }
    let once = || -> Result<_> { Ok([script(f, "failure")?, script(f, "control")?]) };
    let first = once()?;
    require(first == once()?, "unstable script results")?;
    Ok(first)
}
pub(super) fn run(path: &Path) -> Result<bool> {
    require(
        matches!(
            env::var("SWARM_SANDBOX").as_deref(),
            Ok("seatbelt" | "bwrap" | "bwrap+cgroup")
        ),
        "repository probes require a sandboxed Swarmspace gate",
    )?;
    let screen = path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.starts_with("screen-"));
    let policy = read(path)?;
    let mut ok = true;
    for row in array(
        policy
            .get("checks")
            .ok_or_else(|| Error::other("missing checks"))?,
    )? {
        if row.get("preserve") == Some(&J::Bool(true)) {
            continue;
        }
        let f = parse_json(field(row, "example")).map_err(Error::other)?;
        let id = field(row, "name");
        let [passed, control] = observe(&f).map_err(|e| Error::other(format!("{id}: {e}")))?;
        eprintln!("{id} twice: case={passed} control={control}");
        let mut emit = |name: &str, value: bool| {
            println!(
                "{}",
                obj([
                    ("id", string(name)),
                    ("outcome", string(if value { "pass" } else { "fail" }))
                ])
                .to_json_string()
            );
            ok &= value;
        };
        if screen {
            emit(id, passed || !control)
        } else {
            emit(id, passed);
            emit(&format!("{id}-control"), control);
        }
    }
    Ok(ok)
}
