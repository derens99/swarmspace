//! Connect validated reproducers to `swarm improve` bounded repair campaigns.
//!
//! Writes an external private policy and standalone probe check scripts (so
//! `goal_session::improve` can execute them inside its own gate sandbox
//! without nesting Seatbelt/bubblewrap). Workers never receive write access
//! to the generated policy or check scripts.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Error};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::config::expand_swarm_path;
use crate::goal_session::{self, ImprovementOptions, Request};
use crate::json::{field, obj, string, strings, JsonVal as J};
use crate::ledger::{self, LedgerEvent};
use crate::process::read_git;
use crate::run_record::write_atomic;
use crate::util::now_unix;

use super::{adapter_import_roots, load_approved_report, observe, validate};

/// Options for running bounded repairs on one or more reproduced issues.
#[derive(Clone, Debug)]
pub struct RepairOptions<'a> {
    pub test: &'a str,
    pub jobs: usize,
    pub max_rounds: usize,
    pub max_cost_usd: Option<f64>,
    pub runner: &'a [&'a str],
    pub json: bool,
}

/// One validated reproduced issue ready to become a policy check.
#[derive(Clone, Debug)]
pub struct RepairItem {
    pub id: String,
    pub issue: String,
    pub kind: String,
    pub crate_root: String,
    pub import_roots: Vec<String>,
    pub failure: String,
    pub control: String,
    pub paths: Vec<String>,
    pub reason: String,
}

const PY_CHECK_HARNESS: &str = r#"import json, os, subprocess, sys, tempfile

def run_body(body, roots):
    wrapper = (
        "import json, sys\n"
        f"sys.path[:0] = json.loads({json.dumps(roots)!r})\n"
        "try:\n"
        "    exec(compile(sys.stdin.read(), '<probe>', 'exec'), {'__name__': '__main__'})\n"
        "except AssertionError as error:\n"
        "    frame = error.__traceback__\n"
        "    while frame.tb_next:\n"
        "        frame = frame.tb_next\n"
        "    if frame.tb_frame.f_code.co_filename != '<probe>':\n"
        "        raise\n"
        "    print('assertion', frame.tb_lineno)\n"
        "    sys.exit(42)\n"
        "print('completed')\n"
    )
    cmd = ['uv', 'run', '--offline', '--no-project', '--no-config', 'python', '-I', '-S', '-B', '-c', wrapper]
    with tempfile.TemporaryDirectory(prefix='swarm-uv-') as cache_dir:
        env = dict(os.environ)
        env['UV_CACHE_DIR'] = cache_dir
        proc = subprocess.run(cmd, input=body, text=True, capture_output=True, timeout=25, env=env)
    lines = proc.stdout.splitlines()
    last = lines[-1] if lines else ''
    if proc.returncode == 0 and last == 'completed':
        return 'pass'
    if proc.returncode == 42 and last.startswith('assertion ') and last.split(' ', 1)[1].isdigit():
        return 'fail'
    sys.stderr.write(proc.stderr[:600])
    return 'error'

def read_file(p):
    with open(p, 'r', encoding='utf-8') as f:
        return f.read()

roots = json.loads(sys.argv[3]) if len(sys.argv) > 3 else ['src', '.']
failure = run_body(read_file(sys.argv[1]), roots)
control = run_body(read_file(sys.argv[2]), roots)
if control != 'pass':
    sys.stderr.write(f'control={control} failure={failure}\n')
    sys.exit(2)
if failure == 'fail':
    sys.exit(1)
if failure == 'pass':
    sys.exit(0)
sys.exit(2)
"#;

const RUST_CHECK_HARNESS: &str = r#"#!/bin/sh
set -eu
fail_src="$1"
ctrl_src="$2"
crate_root="${3:-}"
if [ -n "$crate_root" ]; then
    lib_src="$crate_root/src/lib.rs"
else
    lib_src="src/lib.rs"
fi
work=$(mktemp -d "${TMPDIR:-/tmp}/swarm-probe.XXXXXX")
trap 'rm -rf "$work"' EXIT
if ! rustc --edition=2021 --crate-name subject --crate-type=lib "$lib_src" -o "$work/libsubject.rlib" 2>"$work/lib.err"; then
    cat "$work/lib.err" >&2
    exit 2
fi
run_one() {
    src="$1"
    name="$2"
    {
        printf 'fn main() {\n'
        cat "$src"
        printf '\nprintln!("completed");\n}\n'
    } > "$work/$name.rs"
    if ! rustc --edition=2021 -D dead_code --extern "subject=$work/libsubject.rlib" -o "$work/$name" "$work/$name.rs" 2>"$work/$name.err"; then
        cat "$work/$name.err" >&2
        printf 'error'
        return
    fi
    set +e
    "$work/$name" >"$work/$name.out" 2>"$work/$name.err"
    code=$?
    set -e
    last=$(tail -n 1 "$work/$name.out" 2>/dev/null || true)
    if [ "$code" -eq 0 ] && [ "$last" = "completed" ]; then
        printf 'pass'
    elif [ "$code" -eq 101 ] && grep -q 'panicked at' "$work/$name.err" && grep -q 'assertion' "$work/$name.err"; then
        printf 'fail'
    else
        cat "$work/$name.err" >&2
        printf 'error'
    fi
}
ctrl=$(run_one "$ctrl_src" ctrl)
fail=$(run_one "$fail_src" fail)
if [ "$ctrl" != "pass" ]; then
    printf 'control=%s failure=%s\n' "$ctrl" "$fail" >&2
    exit 2
fi
if [ "$fail" = "fail" ]; then
    exit 1
fi
if [ "$fail" = "pass" ]; then
    exit 0
fi
exit 2
"#;

fn create_policy_dir(policy_root: &Path, repo: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(policy_root)?;
    let home = policy_root.canonicalize()?;
    if home.starts_with(repo) {
        return Err(Error::other(
            "keep SWARM_HOME outside the target repository",
        ));
    }
    let prefix = format!("fix-{}-{}", now_unix(), std::process::id());
    for n in 0u64.. {
        let dir = home.join(format!("{prefix}-{n}"));
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

fn sanitize_check_name(raw: &str) -> String {
    let mut out: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '-'
            }
        })
        .collect();
    out = out.trim_matches('-').to_owned();
    if out.is_empty() {
        "repro".to_owned()
    } else if out.len() > 48 {
        out[..48].to_owned()
    } else {
        out
    }
}

fn validate_tracked_paths(repo: &Path, rev: &str, raw_paths: &[String]) -> io::Result<Vec<String>> {
    let mut valid = Vec::new();
    let mut seen = BTreeSet::new();
    for path in raw_paths {
        if path.is_empty()
            || path.starts_with('/')
            || path.contains("..")
            || path.contains(char::is_control)
        {
            continue;
        }
        let entry = read_git(repo, &["ls-tree", rev, "--", path]).unwrap_or_default();
        if (entry.starts_with("100644 blob ") || entry.starts_with("100755 blob "))
            && seen.insert(path.clone())
        {
            valid.push(path.clone());
        }
    }
    Ok(valid)
}

fn shell_quote(path: &Path) -> String {
    let s = path.to_string_lossy();
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn shell_quote_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// Extract a [`RepairItem`] from an approved, reproduced audit report JSON.
///
/// When `explicit_paths` is `Some(paths)` (and non-empty), edit authorization
/// is strictly restricted to those validated paths and NEVER broadened by
/// retrieved source excerpts.
pub fn item_from_report(
    repo: &Path,
    head: &str,
    id: &str,
    report: &J,
    explicit_paths: Option<&[String]>,
) -> io::Result<RepairItem> {
    let p = report
        .get("proposal")
        .ok_or_else(|| Error::other("missing proposal in repair report"))?;
    validate(p)?;
    let crate_root = report
        .get("adapter")
        .map(|a| field(a, "root_dir"))
        .unwrap_or("")
        .to_owned();
    let import_roots = adapter_import_roots(report);
    let raw_sources: Vec<String> = report
        .get("sources")
        .and_then(J::as_arr)
        .map(|arr| {
            arr.iter()
                .filter_map(J::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let issue = field(report, "issue");
    let paths = if let Some(explicit) = explicit_paths.filter(|s| !s.is_empty()) {
        let valid = validate_tracked_paths(repo, head, explicit)?;
        if valid.len() != explicit.iter().collect::<BTreeSet<_>>().len() {
            return Err(Error::other(format!(
                "issue {id} declares explicit path(s) that are missing or not regular tracked files at {head}"
            )));
        }
        valid
    } else {
        let candidate_paths = if raw_sources.is_empty() {
            crate::goal::suggestions::issue_paths(repo, issue)?
        } else {
            raw_sources
        };
        let valid = validate_tracked_paths(repo, head, &candidate_paths)?;
        if valid.is_empty() {
            return Err(Error::other(format!(
                "no tracked modifiable source paths found for issue {id}"
            )));
        }
        valid
    };
    Ok(RepairItem {
        id: sanitize_check_name(id),
        issue: issue.to_owned(),
        kind: field(p, "kind").to_owned(),
        crate_root,
        import_roots,
        failure: field(p, "failure").to_owned(),
        control: field(p, "control").to_owned(),
        paths,
        reason: field(p, "reason").to_owned(),
    })
}

/// Build an external policy directory inside `policy_root` with standalone
/// check scripts for `items`.
pub fn write_repair_policy_in(
    policy_root: &Path,
    repo: &Path,
    items: &[RepairItem],
) -> io::Result<(PathBuf, PathBuf)> {
    if items.is_empty() {
        return Err(Error::other("cannot build a repair policy with zero items"));
    }
    let dir = create_policy_dir(policy_root, repo)?;
    let py_harness = dir.join("check_python.py");
    let rs_harness = dir.join("check_rust.sh");
    write_atomic(&py_harness, PY_CHECK_HARNESS.as_bytes())?;
    write_atomic(&rs_harness, RUST_CHECK_HARNESS.as_bytes())?;
    fs::set_permissions(&rs_harness, fs::Permissions::from_mode(0o700))?;

    let mut work_paths = BTreeSet::new();
    let mut checks = Vec::with_capacity(items.len());
    let mut used_names = BTreeSet::new();

    for (idx, item) in items.iter().enumerate() {
        let mut name = item.id.clone();
        if !used_names.insert(name.clone()) {
            name = format!("{name}-{idx}");
            used_names.insert(name.clone());
        }
        let ext = if item.kind == "rust" { "rs" } else { "py" };
        let fail_path = dir.join(format!("{name}.failure.{ext}"));
        let ctrl_path = dir.join(format!("{name}.control.{ext}"));
        write_atomic(&fail_path, item.failure.as_bytes())?;
        write_atomic(&ctrl_path, item.control.as_bytes())?;

        let command = if item.kind == "rust" {
            if item.crate_root.is_empty() {
                format!(
                    "sh {} {} {}",
                    shell_quote(&rs_harness),
                    shell_quote(&fail_path),
                    shell_quote(&ctrl_path)
                )
            } else {
                format!(
                    "sh {} {} {} {}",
                    shell_quote(&rs_harness),
                    shell_quote(&fail_path),
                    shell_quote(&ctrl_path),
                    shell_quote_str(&item.crate_root)
                )
            }
        } else {
            let mut roots = item.import_roots.clone();
            for default in ["src", "."] {
                if !roots.iter().any(|r| r == default) {
                    roots.push(default.to_owned());
                }
            }
            let roots_json = strings(&roots).to_json_string();
            format!(
                "d=$(mktemp -d \"${{TMPDIR:-/tmp}}/swarm-uv.XXXXXX\") && trap 'rm -rf \"$d\"' EXIT && UV_CACHE_DIR=\"$d\" uv run --offline --no-project --no-config python -B {} {} {} {}",
                shell_quote(&py_harness),
                shell_quote(&fail_path),
                shell_quote(&ctrl_path),
                shell_quote_str(&roots_json)
            )
        };
        for path in &item.paths {
            work_paths.insert(path.clone());
        }
        let example = format!(
            "{} (Contract evidence: {})",
            truncate_single_line(&item.issue, 220),
            truncate_single_line(&item.reason, 220)
        );
        checks.push(obj([
            ("name", string(&name)),
            ("command", string(command)),
            ("preserve", J::Bool(false)),
            ("feedback", J::Bool(true)),
            ("paths", strings(&item.paths)),
            ("example", string(example)),
        ]));
    }

    let work_vec: Vec<String> = work_paths.into_iter().collect();
    let policy = obj([
        ("repository", string(repo.display())),
        ("checks", J::Arr(checks)),
        ("work_paths", strings(&work_vec)),
        ("repair_paths", strings(&work_vec)),
        ("timeout_s", J::Num(1800.0)),
    ]);
    let policy_path = dir.join("policy.json");
    write_atomic(&policy_path, policy.to_json_string().as_bytes())?;
    Ok((dir, policy_path))
}

/// Build an external policy directory under `$SWARM_HOME/fix-policies`.
pub fn write_repair_policy(repo: &Path, items: &[RepairItem]) -> io::Result<(PathBuf, PathBuf)> {
    let policy_root = expand_swarm_path("~/.swarm/fix-policies");
    write_repair_policy_in(&policy_root, repo, items)
}

fn truncate_single_line(text: &str, max_chars: usize) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.chars().count() <= max_chars {
        trimmed
    } else {
        let mut out: String = trimmed.chars().take(max_chars.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}

/// Run bounded repairs via `goal_session::improve_with_report` for `items`.
/// Refuses to run if `HEAD` moved away from `pinned_head`.
pub fn execute_items(
    repo: &Path,
    pinned_head: &str,
    items: &[RepairItem],
    objective: &str,
    opts: &RepairOptions<'_>,
) -> io::Result<(bool, J)> {
    if opts.runner.first().is_none_or(|s| s.trim().is_empty()) {
        return Err(Error::other(
            "repair requires an explicit runner after '--'",
        ));
    }
    let current_head = read_git(repo, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    if current_head != pinned_head {
        return Err(Error::other(format!(
            "HEAD moved from audited commit {pinned_head} to {current_head}; re-run audit before repairing"
        )));
    }
    let (policy_dir, policy_path) = write_repair_policy(repo, items)?;
    let runner_owned: Vec<String> = opts.runner.iter().map(|s| (*s).to_owned()).collect();
    let request = Request {
        repo,
        objective,
        policy: &policy_path,
        runner: &runner_owned,
        test: opts.test,
        jobs: opts.jobs.clamp(1, 16),
        max_tasks: None,
        out_dir: None,
        json: false,
    };
    let options = ImprovementOptions {
        execute: true,
        max_rounds: opts.max_rounds.clamp(1, 100),
        max_cost_usd: opts.max_cost_usd,
    };
    let (ok, improve_report) = goal_session::improve_with_report(request, options)?;

    // Record repair attempts ONLY for items that were actually dispatched in
    // `history[*].checks` (never for unassigned items or failed baselines).
    let dispatched: BTreeSet<&str> = improve_report
        .get("history")
        .and_then(J::as_arr)
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("checks").and_then(J::as_arr))
        .flatten()
        .filter_map(J::as_str)
        .collect();
    if !dispatched.is_empty() {
        let passed_set: BTreeSet<&str> = improve_report
            .get("passed")
            .and_then(J::as_arr)
            .map(|arr| arr.iter().filter_map(J::as_str).collect())
            .unwrap_or_default();
        let per_item_cost = improve_report
            .get("cost_usd")
            .and_then(J::as_f64)
            .filter(|c| c.is_finite() && *c >= 0.0)
            .map(|c| c / dispatched.len() as f64);
        for item in items {
            if !dispatched.contains(item.id.as_str()) {
                continue;
            }
            let verified = ok && passed_set.contains(item.id.as_str());
            let _ = ledger::record_event(
                repo,
                &item.paths,
                pinned_head,
                LedgerEvent::RepairAttempt { verified },
                per_item_cost,
            );
        }
    }

    let mut out = BTreeMap::new();
    out.insert("policy_dir".to_owned(), string(policy_dir.display()));
    out.insert("policy_path".to_owned(), string(policy_path.display()));
    out.insert("improve_ok".to_owned(), J::Bool(ok));
    out.insert("improve".to_owned(), improve_report);
    Ok((ok, J::Obj(out)))
}

/// Re-verify an approved audit report on the exact audited commit and run a
/// bounded repair campaign. Refuses if `HEAD` has moved since `--audit`.
pub fn repair_report(repo: &Path, report_path: &Path, opts: &RepairOptions<'_>) -> io::Result<J> {
    let report = load_approved_report(report_path)?;
    let p = report
        .get("proposal")
        .ok_or_else(|| Error::other("missing proposal in --repair report"))?;
    let crate_root = report
        .get("adapter")
        .map(|a| field(a, "root_dir"))
        .unwrap_or("");
    let import_roots = adapter_import_roots(&report);
    let repo = repo
        .canonicalize()
        .map_err(|e| Error::other(format!("{}: {e}", repo.display())))?;
    let head = read_git(&repo, &["rev-parse", "--verify", "HEAD^{commit}"])?;
    let audited_base = field(&report, "base");
    if !audited_base.is_empty() && audited_base != head {
        return Err(Error::other(format!(
            "--repair aborted: audited commit {audited_base} differs from HEAD {head}; re-run --audit"
        )));
    }

    // Confirm the bug still reproduces on the pinned commit before spawning workers.
    let mut runs = Vec::new();
    let baseline_status = observe(&repo, &head, p, crate_root, &import_roots, &mut runs)?;
    if baseline_status != "reproduced" {
        return Err(Error::other(format!(
            "--repair aborted: expected reproducer to fail on HEAD, got {baseline_status}"
        )));
    }

    let item = item_from_report(&repo, &head, "repro-fix", &report, None)?;
    let objective = format!(
        "Fix the reproduced issue without modifying tests or weakening contracts. Issue: {}",
        truncate_single_line(&item.issue, 400)
    );
    let (ok, repair_result) =
        execute_items(&repo, &head, std::slice::from_ref(&item), &objective, opts)?;
    let improve = repair_result.get("improve").cloned().unwrap_or(J::Null);
    let status = if ok && field(&improve, "status") == "verified" {
        "repaired"
    } else {
        "repair_incomplete"
    };
    Ok(obj([
        ("status", string(status)),
        ("base", string(&head)),
        ("issue", string(&item.issue)),
        ("baseline_status", string(baseline_status)),
        ("baseline_runs", J::Arr(runs)),
        ("work_paths", strings(&item.paths)),
        (
            "policy_path",
            repair_result.get("policy_path").cloned().unwrap_or(J::Null),
        ),
        (
            "uncertainty",
            report.get("uncertainty").cloned().unwrap_or(string("low")),
        ),
        ("improve", improve),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_check_name_handles_paths_and_punctuation() {
        assert_eq!(
            sanitize_check_name("issue #142 / parse"),
            "issue--142---parse"
        );
        assert_eq!(sanitize_check_name("..."), "repro");
        let long = "a".repeat(80);
        assert_eq!(sanitize_check_name(&long).len(), 48);
    }

    #[test]
    fn write_repair_policy_creates_external_valid_policy_without_env_mutation() {
        let dir = crate::mutation::DetachedCheckoutGuard::new("repair-pol").unwrap();
        let repo = dir.directory().join("repo");
        let policy_root = dir.directory().join("policies");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(&policy_root).unwrap();

        let items = vec![RepairItem {
            id: "issue-1".into(),
            issue: "value() returns 0 instead of 1".into(),
            kind: "python".into(),
            crate_root: String::new(),
            import_roots: vec!["src".into(), ".".into()],
            failure: "from value import value\nassert value() == 1".into(),
            control: "from value import value\nassert isinstance(value(), int)".into(),
            paths: vec!["value.py".into()],
            reason: "explicit contract".into(),
        }];
        let (_pol_dir, pol_path) = write_repair_policy_in(&policy_root, &repo, &items).unwrap();
        let raw = std::fs::read_to_string(&pol_path).unwrap();
        let parsed = crate::json::parse_json(&raw).unwrap();
        assert_eq!(parsed.get("checks").and_then(J::as_arr).unwrap().len(), 1);
        assert!(!pol_path.starts_with(&repo));
        let cmd = field(
            &parsed.get("checks").and_then(J::as_arr).unwrap()[0],
            "command",
        );
        assert!(cmd.contains("UV_CACHE_DIR="));
    }

    #[test]
    fn explicit_paths_strictly_constrain_item_scope() {
        use crate::process::git;
        let dir = crate::mutation::DetachedCheckoutGuard::new("repair-scope").unwrap();
        let repo = dir.directory().join("repo");
        std::fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "--quiet"]).unwrap();
        crate::worker_git::write_tree_file(&repo, "value.py", b"x = 1\n", false).unwrap();
        crate::worker_git::write_tree_file(&repo, "other.py", b"y = 2\n", false).unwrap();
        git(&repo, &["add", "."]).unwrap();
        git(&repo, &["commit", "-qm", "init"]).unwrap();
        let head = git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let report = obj([
            ("issue", string("value.py returns wrong value")),
            ("sources", strings(&["value.py".to_owned()])),
            (
                "proposal",
                obj([
                    ("decision", string("probe")),
                    ("kind", string("python")),
                    ("reason", string("contract")),
                    ("failure", string("assert 1 == 2")),
                    ("control", string("assert 1 == 1")),
                ]),
            ),
        ]);
        let item =
            item_from_report(&repo, &head, "1", &report, Some(&["other.py".to_owned()])).unwrap();
        assert_eq!(item.paths, vec!["other.py".to_owned()]);
        assert!(
            item_from_report(&repo, &head, "1", &report, Some(&["missing.py".to_owned()])).is_err()
        );
    }
}
