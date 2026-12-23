//! Worker reports are data, never shell fragments. This executable runs inside
//! the goal suite gate, outside the candidate's Cargo target directory.
use super::schema::*;
use std::io::{Error, Result};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::{env, fs};
use swarm_queue::json::{field, obj, parse_json, string, JsonVal as J};
use swarm_queue::process::git_command;

fn token(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 160
        && !s.contains("..")
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-=,".contains(&b))
}
pub(super) fn validate(case: &J) -> Result<()> {
    keys(case, &["args", "files", "exit", "contains", "absent"])?;
    let args = list(case, "args")?;
    require(
        (1..=24).contains(&args.len()) && args.iter().all(|a| token(a)),
        "invalid or unsafe CLI arguments",
    )?;
    let flags: &[&str] = match args.as_slice() {
        ["help" | "--help" | "-h" | "--version" | "-V", ..] => &[],
        ["plan", "repo", ..] => &["--json"],
        ["memory", "repo", ..] => &["--memory-dir"],
        ["next", "repo", ..] => &["--json", "--observation", "--goal", "--run"],
        ["inspect", "repo", ..] => &["--json"],
        ["autopilot", "repo", ..] => &["--json", "--run"],
        _ => return Err(Error::other("unsupported discovery command or repository")),
    };
    if !flags.is_empty() {
        for arg in args.iter().skip(2).filter(|a| a.starts_with('-')) {
            require(
                flags.contains(&arg.split('=').next().unwrap()),
                &format!("unsupported probe option {arg}"),
            )?;
        }
    }
    require(
        matches!(case.get("exit").and_then(J::as_u64), Some(0..=2)),
        "invalid expected exit status",
    )?;
    for name in ["contains", "absent"] {
        let values = list(case, name)?;
        require(
            values.len() <= 12
                && values
                    .iter()
                    .all(|s| !s.trim().is_empty() && s.len() <= 512 && !s.contains('\0')),
            "invalid output assertion",
        )?;
    }
    if let Some(files) = case.get("files") {
        let files = files
            .as_obj()
            .ok_or_else(|| Error::other("expected files object"))?;
        require(files.len() <= 5, "too many fixture files")?;
        for (name, text) in files {
            require(
                token(name)
                    && name.as_bytes()[0].is_ascii_alphanumeric()
                    && (name.ends_with(".md") || name.ends_with(".txt") || name.ends_with(".json")),
                "invalid fixture filename",
            )?;
            require(
                text.as_str()
                    .is_some_and(|s| s.len() <= 4096 && !s.contains('\0')),
                "invalid fixture content",
            )?;
        }
    }
    Ok(())
}

struct Lab(PathBuf);
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn fixture() -> Result<Lab> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let root = env::temp_dir().canonicalize()?.join(format!(
        "swarm-finding-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let lab = Lab(root);
    let repo = lab.0.join("repo");
    fs::create_dir_all(repo.join("src"))?;
    fs::write(repo.join("README.md"), "Fixture\n")?;
    fs::write(repo.join("src/lib.rs"), "pub fn sample() {}\n")?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["add", "README.md", "src/lib.rs"],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "fixture",
        ],
    ] {
        require(
            git_command(&repo)
                .env("HOME", &lab.0)
                .args(args)
                .status()?
                .success(),
            "cannot prepare Git fixture",
        )?;
    }
    Ok(lab)
}

#[derive(Debug, PartialEq)]
struct Observation {
    code: i32,
    missing: Vec<usize>,
    forbidden: Vec<usize>,
}
impl Observation {
    fn matches(&self, case: &J) -> bool {
        Some(self.code as u64) == case.get("exit").and_then(J::as_u64)
            && self.missing.is_empty()
            && self.forbidden.is_empty()
    }
}
fn observe(binary: &Path, case: &J) -> Result<Observation> {
    validate(case)?;
    let lab = fixture()?;
    if let Some(files) = case.get("files").and_then(J::as_obj) {
        for (name, text) in files {
            fs::write(lab.0.join(name), text.as_str().unwrap())?;
        }
    }
    let out = Command::new(binary)
        .current_dir(&lab.0)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &lab.0)
        .env("TMPDIR", &lab.0)
        .env("SWARM_HOME", lab.0.join("state"))
        .args(list(case, "args")?)
        .output()?;
    let code = out
        .status
        .code()
        .filter(|n| (0..=2).contains(n))
        .ok_or_else(|| {
            Error::other(format!(
                "CLI crashed or exited unexpectedly: {}",
                out.status
            ))
        })?;
    let output = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let differences = |key: &str, banned: bool| -> Result<Vec<usize>> {
        Ok(list(case, key)?
            .into_iter()
            .enumerate()
            .filter_map(|(i, s)| (output.contains(s) == banned).then_some(i))
            .collect())
    };
    Ok(Observation {
        code,
        missing: differences("contains", false)?,
        forbidden: differences("absent", true)?,
    })
}

fn report(id: &str, pass: bool) {
    println!(
        "{}",
        obj([
            ("id", string(id)),
            ("outcome", string(if pass { "pass" } else { "fail" }))
        ])
        .to_json_string()
    );
}
fn repeat(binary: &Path, case: &J, id: &str) -> Result<bool> {
    let first = observe(binary, case)?;
    let second = observe(binary, case)?;
    eprintln!("{id}: {first:?} / {second:?}");
    require(
        first == second,
        &format!("inconsistent reproduction for {id}"),
    )?;
    Ok(first.matches(case))
}
pub(super) fn run(policy: &Path, binary: &Path) -> Result<bool> {
    let binary = binary.canonicalize()?;
    let screen = policy.file_name().is_some_and(|s| s == "screen.json");
    let policy = read(policy)?;
    let mut ok = true;
    for check in array(
        policy
            .get("checks")
            .ok_or_else(|| Error::other("missing checks"))?,
    )? {
        if check.get("preserve") == Some(&J::Bool(true)) {
            continue;
        }
        let id = field(check, "name");
        let f = parse_json(field(check, "example")).map_err(Error::other)?;
        let control_id = format!("{id}-control");
        let control = repeat(
            &binary,
            f.get("control")
                .ok_or_else(|| Error::other("missing control"))?,
            &control_id,
        )?;
        let pass = repeat(
            &binary,
            f.get("failure")
                .ok_or_else(|| Error::other("missing failure"))?,
            id,
        )?;
        if screen {
            // Only a reproducible failure with a passing control becomes work.
            report(id, pass || !control);
            ok &= pass || !control;
        } else {
            report(id, pass);
            report(&control_id, control);
            ok &= pass && control;
        }
    }
    Ok(ok)
}
