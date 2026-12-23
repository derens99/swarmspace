//! Internal driver for the CLI and repository discovery scripts. Only the coordinator chooses
//! the executable, commands, branch names and trusted input directories.
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::io::{Error, Result};
use std::path::Path;
use std::process::ExitCode;
use swarm_queue::json::{field, obj, parse_json, string, strings, JsonVal as J};
use swarm_queue::lifecycle::write_atomic;
use swarm_queue::process::git_command;
use swarm_queue::util::sh_quote;

#[path = "discover/probe.rs"]
mod probe;

#[path = "discover/repository.rs"]
mod repository;
#[path = "discover/source_probe.rs"]
mod source_probe;

#[path = "discover/schema.rs"]
mod schema;
#[path = "discover/selection.rs"]
mod selection;
use schema::*;

const SCOPE: &str = include_str!("../../../selfhost/discovery/paths.txt");
fn prepare(dir: &Path) -> Result<()> {
    let cli = dir.join("swarm");
    let cli = cli
        .to_str()
        .ok_or_else(|| Error::other("CLI path must be UTF-8"))?;
    let template = include_str!("../../../selfhost/discovery/investigate.txt");
    for area in include_str!("../../../selfhost/discovery/areas.tsv").lines() {
        let (name, scope) = area
            .split_once('\t')
            .ok_or_else(|| Error::other("invalid discovery area"))?;
        let body = template
            .replace("AREA", scope)
            .replace("KEY", name)
            .replace("BINARY", cli);
        let task = format!(
            "---\nname: {name}\naccept: test -s selfhost/findings/{name}.json\n---\n{body}{SCOPE}"
        );
        write_atomic(&dir.join(format!("tasks/{name}.md")), task.as_bytes())?;
    }
    Ok(())
}
fn save(path: &Path, data: &J) -> Result<()> {
    write_atomic(path, data.to_json_string().as_bytes())
}
fn git(args: &[&str]) -> Result<String> {
    let out = git_command(Path::new(".")).args(args).output()?;
    if !out.status.success() {
        // git diff --check writes its diagnostics to stdout.
        let details = if args.starts_with(&["diff", "--check"]) && out.stderr.is_empty() {
            &out.stdout
        } else {
            &out.stderr
        };
        return Err(Error::other(format!(
            "git {} failed ({}): {}",
            args[0],
            out.status,
            String::from_utf8_lossy(details)
                .chars()
                .take(2048)
                .collect::<String>()
        )));
    }
    String::from_utf8(out.stdout).map_err(Error::other)
}

fn commit(id: &str) -> Result<()> {
    require(
        matches!(id.len(), 40 | 64) && id.bytes().all(|c| c.is_ascii_hexdigit()),
        "expected a full commit ID",
    )
}

// Read only committed regular blobs, never a worker path. Check the whole
// delta against the expected set before interpreting a single report.
fn report_blobs(base: &str, tip: &str, names: &[&str]) -> Result<BTreeMap<String, String>> {
    commit(base)?;
    commit(tip)?;
    require(
        git(&["rev-parse", "HEAD"])?.trim() == base,
        "HEAD moved during discovery",
    )?;
    git(&["merge-base", "--is-ancestor", base, tip])?;
    let wanted: BTreeSet<_> = names
        .iter()
        .map(|n| format!("selfhost/findings/{n}.json"))
        .collect();
    let delta = git(&["diff", "--no-renames", "--name-only", "-z", base, tip])?;
    require(
        delta.split_terminator('\0').collect::<BTreeSet<_>>()
            == wanted.iter().map(String::as_str).collect(),
        "unexpected or missing finding files",
    )?;
    names
        .iter()
        .map(|name| {
            let path = format!("selfhost/findings/{name}.json");
            let info = git(&["ls-tree", "-l", tip, "--", &path])?;
            let mut parts = info.split_whitespace();
            require(
                parts.next() == Some("100644") && parts.next() == Some("blob"),
                &format!("expected regular file {path}"),
            )?;
            let blob = parts.next().ok_or_else(|| Error::other("missing blob"))?;
            require(
                parts
                    .next()
                    .and_then(|s| s.parse::<usize>().ok())
                    .is_some_and(|n| n <= 32768),
                &format!("oversized report {path}"),
            )?;
            Ok((name.to_string(), git(&["cat-file", "blob", blob])?))
        })
        .collect()
}

fn reports(base: &str, tip: &str, names: &[&str]) -> Result<BTreeMap<String, J>> {
    report_blobs(base, tip, names)?
        .into_iter()
        .map(|(id, raw)| {
            let value = parse_json(&raw).map_err(|e| Error::other(format!("{id}: {e}")))?;
            Ok((id, value))
        })
        .collect()
}

fn validate(f: &J) -> Result<()> {
    keys(
        f,
        &["title", "reason", "impact", "paths", "failure", "control"],
    )?;
    for key in ["title", "reason"] {
        let s = field(f, key);
        require(
            !s.trim().is_empty() && s.len() <= 1500 && !s.chars().any(char::is_control),
            &format!("invalid finding {key}"),
        )?;
    }
    require(
        matches!(field(f, "impact"), "high" | "medium" | "low"),
        "invalid impact",
    )?;
    let paths = list(f, "paths")?;
    require(
        (1..=3).contains(&paths.len())
            && paths.iter().collect::<BTreeSet<_>>().len() == paths.len(),
        "expected 1–3 distinct paths",
    )?;
    for path in paths {
        let valid = SCOPE.lines().any(|p| p == path);
        require(
            valid && git(&["ls-tree", "HEAD", "--", path])?.starts_with("100644 blob "),
            &format!("invalid repair path {path}"),
        )?;
    }
    for kind in ["failure", "control"] {
        probe::validate(
            f.get(kind)
                .ok_or_else(|| Error::other(format!("missing {kind}")))?,
        )?;
    }
    require(
        ["args", "files"]
            .iter()
            .any(|key| f.get("failure").unwrap().get(key) != f.get("control").unwrap().get(key)),
        "identical failure and control",
    )
}

fn policy(dir: &Path, name: &str, issues: &[(String, &J)], screen: bool) -> Result<()> {
    let policy = dir.join(name);
    let mut checks = vec![];
    let mut paths = BTreeSet::new();
    for (id, f) in issues {
        let scope = list(f, "paths")?
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        paths.extend(scope.iter().cloned());
        checks.push(obj([
            ("name", string(id)),
            ("paths", strings(&scope)),
            ("preserve", J::Bool(false)),
            ("example", string(f.to_json_string())),
        ]));
        if !screen {
            checks.push(obj([
                ("name", string(format!("{id}-control"))),
                ("preserve", J::Bool(true)),
            ]));
        }
    }
    let quote = |p: &Path| {
        p.to_str()
            .map(sh_quote)
            .ok_or_else(|| Error::other("discovery paths must be UTF-8"))
    };
    let suite = if issues.iter().any(|(_, f)| f.get("kind").is_some()) {
        format!(
            "exec {} source-probe {}",
            quote(&env::current_exe()?)?,
            quote(&policy)?
        )
    } else {
        format!(
        "cargo build --offline --locked -q -p swarm-cli --target-dir target >&2 || exit 2; exec {} probe {} target/debug/swarm",
        quote(&env::current_exe()?)?, quote(&policy)?
    )
    };
    let paths: Vec<_> = paths.into_iter().collect();
    save(
        &policy,
        &obj([
            ("repository", string(env::current_dir()?.display())),
            ("timeout_s", J::Num(1800.)),
            ("work_paths", strings(&paths)),
            ("repair_paths", strings(&paths)),
            ("checks", J::Arr(checks)),
            ("suite", string(suite)),
        ]),
    )
}

fn collect(dir: &Path, base: &str, tip: &str) -> Result<()> {
    let reports = reports(base, tip, &["planning", "interface", "review"])?;
    let mut items = BTreeMap::new();
    for (area, rows) in reports {
        let rows = array(&rows)?;
        require(
            rows.len() <= 2,
            "more than two findings from one investigator",
        )?;
        for (i, f) in rows.iter().enumerate() {
            let id = format!("{area}-{}", i + 1);
            validate(f).map_err(|e| Error::other(format!("{id}: {e}")))?;
            items.insert(id, f.clone());
        }
    }
    let mut task = format!(
        "---\nname: triage\naccept: test -s selfhost/findings/rank.json\n---\n{}",
        include_str!("../../../selfhost/discovery/rank.txt")
    );
    for (id, f) in &items {
        task.push_str(&obj([("id", string(id)), ("finding", f.clone())]).to_json_string());
        task.push('\n');
    }
    write_atomic(&dir.join("triage.md"), task.as_bytes())?;
    if !items.is_empty() {
        policy(
            dir,
            "screen.json",
            &items
                .iter()
                .map(|(k, v)| (k.clone(), v))
                .collect::<Vec<_>>(),
            true,
        )?;
    }
    save(&dir.join("findings.json"), &J::Obj(items))
}
fn select(dir: &Path, base: &str, tip: &str) -> Result<()> {
    let mut reports = reports(base, tip, &["rank"])?;
    let rank = reports.remove("rank").unwrap();
    let items = read(&dir.join("findings.json"))?;
    let audit = read(&dir.join("screen-report.json"))?;
    let accepted = selection::ranked(&items, &audit, &rank, base)?;
    for (_, f) in &accepted {
        validate(f)?;
    }
    save(&dir.join("rank.json"), &rank)?;
    if !accepted.is_empty() {
        policy(dir, "repairs.json", &accepted, false)?;
    }
    save(
        &dir.join("selected.json"),
        &strings(&accepted.into_iter().map(|(id, _)| id).collect::<Vec<_>>()),
    )
}
fn run() -> Result<bool> {
    let args: Vec<_> = env::args().skip(1).collect();
    match args.as_slice() {
        [mode, dir] if mode == "prepare" => prepare(Path::new(dir))?,
        [mode, dir, base, tip] if mode == "collect" => collect(Path::new(dir), base, tip)?,
        [mode, dir, base, tip] if mode == "select" => select(Path::new(dir), base, tip)?,
        [mode, policy, binary] if mode == "probe" => {
            return probe::run(Path::new(policy), Path::new(binary))
        }
        [mode, path] if mode == "source-probe" => return source_probe::run(Path::new(path)),
        [mode, dir, rest @ ..] if mode == "repository" => repository::drive(Path::new(dir), rest)?,
        _ => {
            return Err(Error::other(
                "use sh scripts/discover-self.sh or sh scripts/discover-repo.sh",
            ))
        }
    }
    Ok(true)
}
fn main() -> ExitCode {
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("discovery: {e}");
            ExitCode::from(2)
        }
    }
}
