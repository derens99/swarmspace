//! Freeze an independent set of CLI checks outside this checkout. The suite
//! runs the candidate executable against disposable, offline repositories.
use std::env;
use std::fs;
use std::io::{self, Error};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Output};
use swarm_queue::json::{field, obj, parse_json, string, strings, JsonVal as J};
use swarm_queue::process::git_command;
use swarm_queue::util::sh_quote;

const PILOT: &str = "crates/swarm-queue/src/autopilot/execute.rs";
const REVIEW: &str = "crates/swarm-cli/src/review.rs";
const CLI: &str = "crates/swarm-cli/src/main.rs";

// In dispatch order. Changes to a check only take effect on a fresh export.
const TARGETS: [(&str, &str, &str); 6] = [
    ("iteration-cap", PILOT, "Autopilot must honor an explicit --max-iterations 1 with --until-empty. The CLI already resolves the omitted limit to 100."),
    ("baseline-error", PILOT, "If an Autopilot goal baseline exits 2, stop for review with an error even under --on-failure skip. Do not quarantine an infrastructure failure or dispatch another worker. Keep skipping ordinary failed candidate revisions."),
    ("policy-selection", REVIEW, "Reject --autopilot and --policy together on next and feedback as ambiguous, with status 2 and both flag names before reading either policy."),
    ("help-arity", CLI, "Reject trailing arguments to swarm help <command> with status 2 and the unexpected word. Keep swarm help and swarm help <command> working."),
    ("project-baseline", PILOT, "Under --on-failure skip, Autopilot must stop on a red project baseline, retain its review checkpoint and never quarantine a task when no candidate ran. Keep skip working for a failed submission. Prefer a positive test for a failed candidate over matching error strings. Preserve the existing broken goal probe stop."),
    ("report-policy", "crates/swarm-queue/src/goal_session/improve.rs", "Include policy_hash in every prepared improvement report (audit and execution), matching the pinned policy hash used in goal-checks.json. Keep stdout JSON machine readable. Never reread a changed policy to produce this hash."),
];

fn export(out: &Path) -> io::Result<()> {
    let repo = env::current_dir()?.canonicalize()?;
    if !repo.join(PILOT).is_file() {
        return Err(Error::other("run from the Swarmspace repository root"));
    }
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    if parent.starts_with(&repo) || out.file_name().is_none() {
        return Err(Error::other(
            "choose a new directory outside the repository",
        ));
    }
    let out = parent.join(out.file_name().unwrap());
    fs::DirBuilder::new().mode(0o700).create(&out)?;
    let probe = out.join("probe");
    fs::copy(env::current_exe()?, &probe)?;
    let suite = format!("cargo build --offline --locked -q -p swarm-cli --target-dir target >&2 || exit 2; exec {} probe target/debug/swarm",
        sh_quote(probe.to_str().ok_or_else(|| Error::other("probe path must be UTF-8"))?));
    let mut checks = Vec::new();
    let mut paths = Vec::new();
    for (name, path, example) in TARGETS {
        if !paths.iter().any(|p| p == path) {
            paths.push(path.to_owned());
        }
        checks.push(obj([
            ("name", string(name)),
            ("paths", J::Arr(vec![string(path)])),
            ("example", string(example)),
            ("preserve", J::Bool(false)),
        ]));
    }
    checks.push(obj([
        ("name", string("cli-controls")),
        ("preserve", J::Bool(true)),
    ]));
    let policy = obj([
        ("repository", string(repo.display())),
        ("timeout_s", J::Num(3600.0)),
        ("work_paths", strings(&paths)),
        ("repair_paths", strings(&paths)),
        ("suite", string(suite)),
        ("checks", J::Arr(checks)),
    ]);
    let path = out.join("policy.json");
    swarm_queue::lifecycle::write_atomic(&path, policy.to_json_string().as_bytes())?;
    println!("{}", path.display());
    Ok(())
}

struct Lab(PathBuf);
impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture() -> io::Result<Lab> {
    let root = env::temp_dir()
        .canonicalize()?
        .join(format!("swarm-readiness-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&root)?;
    let lab = Lab(root.clone());
    let repo = root.join("repo");
    fs::create_dir(&repo)?;
    for args in [
        &["init", "-q", "-b", "main"][..],
        &["config", "user.name", "Fixture"],
        &["config", "user.email", "fixture@localhost"],
        &["config", "commit.gpgsign", "false"],
        &["commit", "--allow-empty", "-qm", "initial"],
    ] {
        if !git_command(&repo).args(args).status()?.success() {
            return Err(Error::other(format!("fixture setup failed for {args:?}")));
        }
    }
    Ok(lab)
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Fault {
    None,
    Goal,
    Project,
}

fn pilot(binary: &Path, fault: Fault, limit: usize) -> io::Result<bool> {
    let lab = fixture()?;
    let root = &lab.0;
    let repo = root.join("repo");
    // Bubblewrap gives each worker a private /tmp, so pass the script
    // inline and count its dispatches in the coordinator's logs.
    let worker = "set -eu; cat >/dev/null; echo dispatched; if test -f first; then echo yes >second; else echo yes >first; fi";
    let mut tasks = Vec::new();
    for (name, impact) in [("first", "blocker"), ("second", "friction")] {
        let scope = J::Arr(vec![string(name)]);
        let observation = obj([
            ("goal", string("run-clarity")),
            ("id", string(name)),
            ("problem", string(format!("add {name}"))),
            ("impact", string(impact)),
            ("paths", scope.clone()),
            ("evidence", string("missing output")),
            ("improvement", string("readable output")),
            ("check", string("output is present")),
        ]);
        fs::write(root.join(name), observation.to_json_string())?;
        let check = if fault == Fault::Goal && name == "first" {
            "exit 2".to_owned()
        } else {
            format!("test -s {name}")
        };
        tasks.push(obj([
            ("id", string(name)),
            ("paths", scope),
            ("observation", string(name)),
            ("check", string(check)),
        ]));
    }
    let policy = obj([
        ("goal", string("run-clarity")),
        ("repository", string(repo.display())),
        (
            "test",
            string(if fault == Fault::Project {
                "exit 7"
            } else {
                "true"
            }),
        ),
        (
            "runner",
            J::Arr(vec![string("/bin/sh"), string("-c"), string(worker)]),
        ),
        ("tasks", J::Arr(tasks)),
    ]);
    fs::write(root.join("policy"), policy.to_json_string())?;
    let out = Command::new(binary)
        .current_dir(root)
        .env("SWARM_HOME", root.join("home"))
        .args([
            "autopilot",
            "repo",
            "--policy",
            "policy",
            "--execute",
            "--auto-merge",
            "--until-empty",
            "--on-failure",
            "skip",
            "--max-iterations",
            &limit.to_string(),
        ])
        .output()?;
    let state = repo.join(".git/swarm-autopilot");
    let runs = root
        .join("home/autopilot")
        .join(swarm_queue::config::repo_id_for(&repo))
        .join("runs");
    let mut calls = 0;
    for entry in fs::read_dir(runs)? {
        let log = entry?.path().join("run/agent-1/agent.log");
        if log.try_exists()? {
            let output = swarm_queue::worker_git::read_control_file(&log)
                .ok_or_else(|| Error::other(format!("unreadable worker log {}", log.display())))?;
            calls += output.lines().filter(|line| *line == "dispatched").count();
        }
    }
    let ok = if fault != Fault::None {
        calls == 0
            && out.status.code() == Some(1)
            && String::from_utf8_lossy(&out.stderr).contains("baseline")
            && state.join("active.json").is_file()
            && !repo.join("first").exists()
            && !repo.join("second").exists()
    } else {
        calls == limit
            && out.status.success()
            && repo.join("first").is_file()
            && (repo.join("second").is_file() == (limit == 2))
    } && !state.join("quarantine.json").exists();
    if !ok {
        eprintln!(
            "Autopilot (fault={fault:?}, limit={limit}, calls={calls}): {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(ok)
}

fn report_policy(binary: &Path) -> io::Result<bool> {
    let lab = fixture()?;
    let policy = lab.0.join("policy");
    let mut previous = String::new();
    for command in ["test -s output", "test -f output"] {
        let data = obj([
            ("repository", string(lab.0.join("repo").display())),
            ("work_paths", J::Arr(vec![string("output")])),
            (
                "checks",
                J::Arr(vec![obj([
                    ("name", string("report")),
                    ("paths", J::Arr(vec![string("output")])),
                    ("command", string(command)),
                    ("preserve", J::Bool(false)),
                ])]),
            ),
        ]);
        fs::write(&policy, data.to_json_string())?;
        let out = Command::new(binary)
            .current_dir(&lab.0)
            .env("SWARM_HOME", lab.0.join("home"))
            .args(["improve", "repo", "--json", "--policy"])
            .arg(&policy)
            .output()?;
        if !out.status.success() {
            return Err(Error::other(format!(
                "audit control failed: {}",
                String::from_utf8_lossy(&out.stderr)
            )));
        }
        let report = parse_json(&String::from_utf8_lossy(&out.stdout)).map_err(Error::other)?;
        let digest = field(&report, "policy_hash");
        if field(&report, "status") != "audit"
            || digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            || digest == previous
        {
            return Ok(false);
        }
        previous = digest.to_owned();
    }
    Ok(true)
}

fn rejected(output: Output, words: &[&str]) -> bool {
    let message = String::from_utf8_lossy(&output.stderr);
    output.status.code() == Some(2) && words.iter().all(|s| message.contains(s))
}

fn probe(binary: &Path) -> io::Result<bool> {
    let binary = binary.canonicalize()?;
    let cli = |args: &[&str]| Command::new(&binary).args(args).output();
    let control = cli(&["help"])?.status.success()
        && cli(&["help", "run"])?.status.success()
        && rejected(cli(&["--version", "extra"])?, &["extra"])
        && pilot(&binary, Fault::None, 2)?;
    if !control {
        return Err(Error::other(
            "CLI control failed. Check Git, nested sandbox and disk space",
        ));
    }
    let both = ["--autopilot", "--policy"];
    let results = [
        pilot(&binary, Fault::None, 1)?,
        pilot(&binary, Fault::Goal, 2)?,
        rejected(
            cli(&["next", ".", "--autopilot", "--policy", "missing"])?,
            &both,
        ) && rejected(
            cli(&[
                "feedback",
                ".",
                "--policy",
                "missing",
                "--autopilot",
                "--accept",
                "x",
                "--reason",
                "ok",
            ])?,
            &both,
        ),
        rejected(
            cli(&["help", "run", "unexpected-word"])?,
            &["unexpected-word"],
        ),
        pilot(&binary, Fault::Project, 2)?,
        report_policy(&binary)?,
    ];
    for (id, pass) in TARGETS
        .map(|(id, _, _)| id)
        .into_iter()
        .zip(results)
        .chain([("cli-controls", control)])
    {
        println!(
            "{}",
            obj([
                ("id", string(id)),
                ("outcome", string(if pass { "pass" } else { "fail" }))
            ])
            .to_json_string()
        );
    }
    Ok(results.into_iter().all(|pass| pass))
}

fn run() -> io::Result<bool> {
    let args = env::args_os().skip(1).collect::<Vec<_>>();
    match args.as_slice() {
        [out] => export(Path::new(out)).map(|_| true),
        [mode, binary] if mode == "probe" => probe(Path::new(binary)),
        _ => Err(Error::other(
            "usage: cargo run -p swarm-cli --example v1_readiness -- <new-external-directory>",
        )),
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("v1_readiness: {error}");
            ExitCode::from(2)
        }
    }
}
