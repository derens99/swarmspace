//! End-to-end CLI tests for `swarm fix` covering every P1/P2 finding:
//! exit codes, single-document JSON output, explicit file scope,
//! missing/cyclic prerequisites, duplicate IDs, moved HEAD, separate
//! `--repair-runner`, and accurate ledger accounting.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use swarm_queue::json::{field, parse_json, JsonVal as J};

static NEXT: AtomicU64 = AtomicU64::new(0);

struct Lab {
    root: PathBuf,
    repo: PathBuf,
    home: PathBuf,
    issues: PathBuf,
}

impl Lab {
    fn new(label: &str) -> Self {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let root =
            std::env::temp_dir().join(format!("swarm-fix-cli-{label}-{}-{id}", std::process::id()));
        let repo = root.join("repo");
        let home = root.join("home");
        let issues = root.join("issues");
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&repo).unwrap();
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&issues).unwrap();
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["config", "user.email", "test@example.com"]);
        git(&repo, &["config", "user.name", "Test"]);
        fs::write(repo.join("value.py"), "def value():\n    return 0\n").unwrap();
        fs::write(repo.join("other.py"), "def other():\n    return 0\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-qm", "base"]);
        Self {
            root,
            repo,
            home,
            issues,
        }
    }

    fn write_script(&self, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = self.root.join(name);
        fs::write(&path, format!("#!/bin/sh\nset -eu\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn swarm(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .env("SWARM_HOME", &self.home)
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn audit_script() -> &'static str {
    r#"cat >/dev/null
if [ "$SWARM_AUDIT_STAGE" = investigate ]; then
    printf '%s' '{"decision":"probe","reason":"value must return 1","kind":"python","failure":"from value import value\nassert value() == 1","control":"from value import value\nassert isinstance(value(), int)"}'
else
    printf '%s' '{"decision":"accept","reason":"explicit contract"}'
fi"#
}

#[test]
fn backlog_reports_failure_for_failing_test_and_broken_audit_runner() {
    let lab = Lab::new("failures");
    let audit = lab.write_script("audit.sh", audit_script());
    let broken = lab.write_script("broken.sh", "cat >/dev/null\nexit 9");
    let noop = lab.write_script("noop.sh", "cat >/dev/null\nexit 0");
    fs::write(
        lab.issues.join("1.md"),
        "---\nid: 1\ntitle: value wrong\n---\nvalue() in value.py must return 1.\n",
    )
    .unwrap();

    // Failing investigation runner must exit non-zero and emit single JSON.
    let out = lab.swarm(&[
        "fix",
        "--issues",
        lab.issues.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--json",
        "--",
        "sh",
        broken.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "expected non-zero exit when audit runner fails"
    );
    let parsed = parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
    assert_eq!(field(&parsed, "status"), "error");

    // Failing project test during --execute must exit non-zero and emit single JSON.
    let out = lab.swarm(&[
        "fix",
        "--issues",
        lab.issues.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--execute",
        "--test",
        "exit 1",
        "--repair-runner",
        &format!("sh '{}'", noop.display()),
        "--json",
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "expected non-zero exit when project test fails"
    );
    let parsed = parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
    assert_eq!(field(&parsed, "status"), "incomplete");
}

#[test]
fn backlog_rejects_duplicate_ids_and_cycles_and_blocks_missing_prerequisites() {
    let lab = Lab::new("graph");
    let audit = lab.write_script("audit.sh", audit_script());

    // Duplicate IDs.
    fs::write(lab.issues.join("a.md"), "---\nid: dup\n---\nvalue.py\n").unwrap();
    fs::write(lab.issues.join("b.md"), "---\nid: dup\n---\nother.py\n").unwrap();
    let out = lab.swarm(&[
        "fix",
        "--issues",
        lab.issues.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("duplicate"));

    // Dependency cycle.
    let _ = fs::remove_file(lab.issues.join("a.md"));
    let _ = fs::remove_file(lab.issues.join("b.md"));
    fs::write(
        lab.issues.join("a.md"),
        "---\nid: a\ndepends_on: [b]\n---\nvalue.py\n",
    )
    .unwrap();
    fs::write(
        lab.issues.join("b.md"),
        "---\nid: b\ndepends_on: [a]\n---\nother.py\n",
    )
    .unwrap();
    let out = lab.swarm(&[
        "fix",
        "--issues",
        lab.issues.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("cycle"));

    // Missing prerequisite must block the issue and exit non-zero under --execute.
    let _ = fs::remove_file(lab.issues.join("a.md"));
    let _ = fs::remove_file(lab.issues.join("b.md"));
    fs::write(
        lab.issues.join("m.md"),
        "---\nid: m\ndepends_on: [missing-99]\n---\nvalue() in value.py must return 1.\n",
    )
    .unwrap();
    let out = lab.swarm(&[
        "fix",
        "--issues",
        lab.issues.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--execute",
        "--test",
        "true",
        "--json",
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    let parsed = parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
    assert_eq!(field(&parsed, "status"), "incomplete");
    let rows = parsed.get("issues").and_then(J::as_arr).unwrap();
    assert_eq!(field(&rows[0], "classification"), "blocked");
}

#[test]
fn explicit_paths_prevent_modifying_other_files_during_backlog_repair() {
    let lab = Lab::new("scope");
    let audit = lab.write_script("audit.sh", audit_script());
    let naughty_worker = lab.write_script(
        "worker.sh",
        "cat >/dev/null\nprintf 'def value():\\n    return 1\\n' > value.py\n",
    );
    fs::write(
        lab.issues.join("s.md"),
        "---\nid: s\npaths: [other.py]\n---\nvalue() in value.py must return 1.\n",
    )
    .unwrap();

    let out = lab.swarm(&[
        "fix",
        "--issues",
        lab.issues.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--execute",
        "--test",
        "true",
        "--max-rounds",
        "1",
        "--repair-runner",
        &format!("sh '{}'", naughty_worker.display()),
        "--json",
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(
        !out.status.success(),
        "worker modifying value.py when only other.py is authorized must fail"
    );
    let parsed = parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
    assert_eq!(field(&parsed, "status"), "incomplete");
}

#[test]
fn separate_repair_runner_verifies_issue_with_pure_json_and_accurate_ledger() {
    let lab = Lab::new("ok");
    let base = git(&lab.repo, &["rev-parse", "HEAD"]);
    let audit = lab.write_script("audit.sh", audit_script());
    let repair = lab.write_script(
        "repair.sh",
        "cat >/dev/null\nprintf 'def value():\\n    return 1\\n' > value.py\n",
    );
    fs::write(
        lab.issues.join("1.md"),
        "---\nid: 1\npaths: [value.py]\n---\nvalue() in value.py must return 1.\n",
    )
    .unwrap();

    let out = lab.swarm(&[
        "fix",
        "--issues",
        lab.issues.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--execute",
        "--test",
        "true",
        "--max-rounds",
        "1",
        "--repair-runner",
        &format!("sh '{}'", repair.display()),
        "--json",
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(
        out.status.success(),
        "stderr: {}\nstdout: {}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let stdout = std::str::from_utf8(&out.stdout).unwrap();
    let parsed = parse_json(stdout).expect("stdout must be exactly one JSON document");
    assert_eq!(field(&parsed, "status"), "verified");
    assert_eq!(field(&parsed, "base"), base);
    // Original branch must remain untouched.
    assert_eq!(git(&lab.repo, &["rev-parse", "HEAD"]), base);

    // Ledger must separate investigations, confirmations, repair attempts and verified repairs.
    let ledger_dir = lab.home.join("ledgers");
    let ledger_file = fs::read_dir(&ledger_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let ledger = parse_json(&fs::read_to_string(ledger_file).unwrap()).unwrap();
    let file_entry = ledger.get("files").unwrap().get("value.py").unwrap();
    assert_eq!(
        file_entry.get("investigations").and_then(J::as_f64),
        Some(1.0)
    );
    assert_eq!(
        file_entry
            .get("confirmed_reproductions")
            .and_then(J::as_f64),
        Some(1.0)
    );
    assert_eq!(
        file_entry.get("repair_attempts").and_then(J::as_f64),
        Some(1.0)
    );
    assert_eq!(
        file_entry.get("verified_repairs").and_then(J::as_f64),
        Some(1.0)
    );
    assert!(matches!(
        file_entry.get("estimated_cost_usd"),
        Some(J::Null)
    ));
}

#[test]
fn repair_aborts_if_head_moved_since_audit_and_emits_single_json() {
    let lab = Lab::new("moved-head");
    let audit = lab.write_script("audit.sh", audit_script());
    let repair = lab.write_script(
        "repair.sh",
        "cat >/dev/null\nprintf 'def value():\\n    return 1\\n' > value.py\n",
    );
    let out = lab.swarm(&[
        "fix",
        "--audit",
        "value() in value.py must return 1",
        lab.repo.to_str().unwrap(),
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(out.status.success());
    let report_path = lab.root.join("audit.json");
    fs::write(&report_path, &out.stdout).unwrap();

    // Advance HEAD after audit; --repair must refuse.
    fs::write(lab.repo.join("other.py"), "def other():\n    return 9\n").unwrap();
    git(&lab.repo, &["add", "."]);
    git(&lab.repo, &["commit", "-qm", "advance"]);

    let out = lab.swarm(&[
        "fix",
        "--repair",
        report_path.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--test",
        "true",
        "--json",
        "--",
        "sh",
        repair.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("differs from HEAD"));

    // On a matching commit, --repair --json must emit exactly one JSON document.
    let audit2 = lab.swarm(&[
        "fix",
        "--audit",
        "value() in value.py must return 1",
        lab.repo.to_str().unwrap(),
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(audit2.status.success());
    let report2 = lab.root.join("audit2.json");
    fs::write(&report2, &audit2.stdout).unwrap();
    let repaired = lab.swarm(&[
        "fix",
        "--repair",
        report2.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--test",
        "true",
        "--max-rounds",
        "1",
        "--json",
        "--",
        "sh",
        repair.to_str().unwrap(),
    ]);
    assert!(
        repaired.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&repaired.stderr)
    );
    let parsed = parse_json(std::str::from_utf8(&repaired.stdout).unwrap())
        .expect("--repair --json must emit pure JSON");
    assert_eq!(field(&parsed, "status"), "repaired");
}

#[test]
fn backlog_blocks_dependents_transitively_regardless_of_input_order() {
    let lab = Lab::new("topo-order");
    let audit = lab.write_script("audit.sh", audit_script());
    let repair = lab.write_script(
        "repair.sh",
        "cat >/dev/null\nprintf 'def value():\\n    return 1\\n' > value.py\n",
    );
    // Child appears BEFORE parent (and alphabetically before zulu); parent is blocked
    // by a missing prerequisite. Both parent and child must be blocked, never dispatched.
    let json_path = lab.root.join("issues.json");
    fs::write(
        &json_path,
        r#"[
  {"id": "alpha", "title": "value wrong", "body": "value() in value.py must return 1", "paths": ["value.py"], "depends_on": ["zulu"]},
  {"id": "zulu", "title": "other wrong", "body": "other() in other.py must return 1", "paths": ["other.py"], "depends_on": ["missing-root"]}
]"#,
    )
    .unwrap();

    let out = lab.swarm(&[
        "fix",
        "--issues",
        json_path.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--execute",
        "--test",
        "true",
        "--repair-runner",
        &format!("sh '{}'", repair.display()),
        "--json",
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    let parsed = parse_json(std::str::from_utf8(&out.stdout).unwrap()).unwrap();
    assert_eq!(field(&parsed, "status"), "incomplete");
    let rows = parsed.get("issues").and_then(J::as_arr).unwrap();
    for row in rows {
        assert_eq!(
            field(row, "classification"),
            "blocked",
            "expected {} to be blocked",
            field(row, "id")
        );
    }
    assert!(matches!(parsed.get("repair"), Some(J::Null)));
}

#[test]
fn backlog_rejects_malformed_json_field_types() {
    let lab = Lab::new("bad-json");
    let audit = lab.write_script("audit.sh", audit_script());
    for bad in [
        r#"[{"id":"a","title":"value must return 1","paths":"other.py"}]"#,
        r#"[{"id":"a","title":"value must return 1","depends_on":"b"}]"#,
        r#"[{"id":"a","title":"value must return 1","paths":[123]}]"#,
        r#"[{"id":"a","title":"value must return 1","depends_on":[""]}]"#,
    ] {
        let json_path = lab.root.join("bad.json");
        fs::write(&json_path, bad).unwrap();
        let out = lab.swarm(&[
            "fix",
            "--issues",
            json_path.to_str().unwrap(),
            lab.repo.to_str().unwrap(),
            "--",
            "sh",
            audit.to_str().unwrap(),
        ]);
        assert!(
            !out.status.success(),
            "malformed JSON must be rejected: {bad}"
        );
    }
}

#[test]
fn ledger_records_only_actually_dispatched_repair_attempts() {
    let lab = Lab::new("ledger-dispatch");
    let audit = lab.write_script(
        "audit.sh",
        r#"input=$(cat)
if [ "$SWARM_AUDIT_STAGE" = investigate ]; then
    case "$input" in
        *"other() in other.py"*)
            printf '%s' '{"decision":"probe","reason":"other must return 1","kind":"python","failure":"from other import other\nassert other() == 1","control":"from other import other\nassert isinstance(other(), int)"}'
            ;;
        *)
            printf '%s' '{"decision":"probe","reason":"value must return 1","kind":"python","failure":"from value import value\nassert value() == 1","control":"from value import value\nassert isinstance(value(), int)"}'
            ;;
    esac
else
    printf '%s' '{"decision":"accept","reason":"explicit contract"}'
fi"#,
    );
    let fix_both = lab.write_script(
        "fix.sh",
        "cat >/dev/null\nif [ -f value.py ]; then printf 'def value():\\n    return 1\\n' > value.py; fi\nif [ -f other.py ]; then printf 'def other():\\n    return 1\\n' > other.py; fi\n",
    );
    let json_path = lab.root.join("two.json");
    fs::write(
        &json_path,
        r#"[
  {"id": "one", "title": "value wrong", "body": "value() in value.py must return 1", "paths": ["value.py"]},
  {"id": "two", "title": "other wrong", "body": "other() in other.py must return 1", "paths": ["other.py"]}
]"#,
    )
    .unwrap();

    // 1. Failing baseline test must record ZERO repair attempts.
    let out = lab.swarm(&[
        "fix",
        "--issues",
        json_path.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--execute",
        "--test",
        "exit 1",
        "--jobs",
        "1",
        "--max-rounds",
        "1",
        "--repair-runner",
        &format!("sh '{}'", fix_both.display()),
        "--json",
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    let ledger_dir = lab.home.join("ledgers");
    let ledger_file = fs::read_dir(&ledger_dir)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let ledger = parse_json(&fs::read_to_string(&ledger_file).unwrap()).unwrap();
    for f in ["value.py", "other.py"] {
        let entry = ledger.get("files").unwrap().get(f).unwrap();
        assert_eq!(
            entry.get("repair_attempts").and_then(J::as_f64),
            Some(0.0),
            "failing baseline must not record repair attempts for {f}"
        );
    }

    // 2. One round with jobs=1 must record repair_attempts=1 for ONLY the 1 dispatched issue.
    let out = lab.swarm(&[
        "fix",
        "--issues",
        json_path.to_str().unwrap(),
        lab.repo.to_str().unwrap(),
        "--execute",
        "--test",
        "true",
        "--jobs",
        "1",
        "--max-rounds",
        "1",
        "--repair-runner",
        &format!("sh '{}'", fix_both.display()),
        "--json",
        "--",
        "sh",
        audit.to_str().unwrap(),
    ]);
    assert!(!out.status.success());
    let ledger = parse_json(&fs::read_to_string(&ledger_file).unwrap()).unwrap();
    let attempts_sum: f64 = ["value.py", "other.py"]
        .iter()
        .map(|f| {
            ledger
                .get("files")
                .unwrap()
                .get(f)
                .unwrap()
                .get("repair_attempts")
                .and_then(J::as_f64)
                .unwrap_or(0.0)
        })
        .sum();
    assert_eq!(
        attempts_sum, 1.0,
        "only the 1 dispatched issue should record a repair attempt"
    );
}
