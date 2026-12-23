//! Campaigns are observed through CLI output, persisted reports, runner calls and Git refs.
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use swarm_queue::json::{json_escape, parse_json, JsonVal};
use swarm_queue::process::git_command;
use swarm_queue::worker_git::read_control_file;

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "improvement-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let repo = root.join("repo");
        fs::create_dir(&root).unwrap();
        fs::create_dir(&repo).unwrap();
        let f = Self { root, repo };
        f.git(&["init", "-b", "main"]);
        f.git(&["config", "swarm.autoMergeMain", "true"]);
        fs::write(f.repo.join("base"), "original\n").unwrap();
        f.git(&["add", "base"]);
        f.git(&["commit", "-m", "base"]);
        f.policy("grep -qx original base");
        fs::write(
            f.root.join("runner.sh"),
            r#"set -eu
echo "called:${SWARM_WORK_PATHS-ambient}"
cat >/dev/null
case "${1-}" in
    fix)
        case "$SWARM_WORK_PATHS" in
            *zeta*) echo good > zeta ;;
            *alpha*) grep -qx good zeta && echo good > alpha ;;
            *) exit 9 ;;
        esac ;;
    stall) echo wrong > zeta ;;
    regress) echo incompatible > zeta ;;
    escape) echo good > zeta; echo forbidden > extra ;;
    *) exit 8 ;;
esac
"#,
        )
        .unwrap();
        f
    }

    fn policy(&self, preserve: &str) {
        // Reverse lexical order distinguishes policy order from sorted check names.
        let policy = format!(
            r#"{{
            "repository":"{}", "work_paths":["zeta","alpha","base"],
            "checks":[
                {{"name":"zeta","paths":["zeta"],"command":"test -f zeta && grep -Eq '^(good|incompatible)$' zeta","preserve":false}},
                {{"name":"alpha","paths":["alpha"],"command":"test -f alpha && grep -qx good alpha","preserve":false}},
                {{"name":"compat","paths":["zeta"],"command":"test ! -f zeta || ! grep -qx incompatible zeta","preserve":false}},
                {{"name":"keep","paths":["base"],"command":"{preserve}","preserve":true}}
            ]
        }}"#,
            json_escape(self.repo.to_str().unwrap())
        );
        fs::write(self.root.join("policy.json"), policy).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let out = git_command(&self.repo).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?} {out:?}");
        String::from_utf8(out.stdout).unwrap().trim().into()
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
        cmd.current_dir(&self.repo)
            .env("SWARM_HOME", self.root.join("home"))
            .env(
                "SWARM_DEFAULT_RUNNER",
                format!("sh {}/runner.sh", self.root.display()),
            )
            .args(["improve", ".", "--json", "--policy"])
            .arg(self.root.join("policy.json"));
        cmd
    }

    fn execute(&self, mode: &str, gate: &str, flags: &[&str]) -> Output {
        self.execution(mode, gate, flags).output().unwrap()
    }

    // A Linux sandbox has a private /tmp. Pass the script as an argument
    // and observe its stdout through the coordinator's own log.
    fn execution(&self, mode: &str, gate: &str, flags: &[&str]) -> Command {
        let mut cmd = self.command();
        cmd.args(["--execute", "--test", gate])
            .args(flags)
            .args(["--", "sh", "-c"])
            .arg(fs::read_to_string(self.root.join("runner.sh")).unwrap())
            .args(["fixture", mode]);
        cmd
    }

    fn calls(&self) -> Vec<String> {
        let mut calls = Vec::new();
        for dir in self.campaigns() {
            let mut rounds: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.join("agent-1/agent.log").is_file())
                .collect();
            rounds.sort_by_key(|p| {
                p.file_name()
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .strip_prefix("round-")
                    .map_or(1, |s| s.parse::<usize>().unwrap())
            });
            for round in rounds {
                let log = read_control_file(&round.join("agent-1/agent.log")).unwrap();
                for value in log.lines().filter_map(|l| l.strip_prefix("called:")) {
                    let paths = parse_json(value).unwrap();
                    let paths = paths.as_arr().unwrap();
                    assert_eq!(paths.len(), 1, "{paths:?}");
                    calls.push(paths[0].as_str().unwrap().to_owned());
                }
            }
        }
        calls
    }

    fn campaigns(&self) -> impl Iterator<Item = PathBuf> {
        fs::read_dir(self.root.join("home/improvements"))
            .into_iter()
            .flatten()
            .map(|entry| entry.unwrap().path())
    }

    fn report(&self, out: Output, status: &str, rounds: u64) -> JsonVal {
        assert_eq!(
            out.status.success(),
            matches!(status, "audit" | "verified"),
            "{out:?}"
        );
        let stdout = std::str::from_utf8(&out.stdout).unwrap();
        let report = parse_json(stdout.lines().last().expect("missing report")).expect(stdout);
        assert_eq!(field(&report, "status"), status, "{out:?}");
        assert_eq!(
            report.get("rounds").unwrap().as_u64(),
            Some(rounds),
            "{report:?}"
        );
        let dir = Path::new(field(&report, "directory"));
        assert_eq!(dir.parent().unwrap(), self.root.join("home/improvements"));
        assert!(dir
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("improve-"));
        assert_eq!(fs::metadata(dir).unwrap().permissions().mode() & 0o077, 0);
        assert!(
            String::from_utf8_lossy(&out.stderr).contains(field(&report, "directory")),
            "{out:?}"
        );
        if dir.join("goal-checks.json").is_file() {
            let evidence =
                parse_json(&fs::read_to_string(dir.join("goal-checks.json")).unwrap()).unwrap();
            assert_eq!(
                field(&report, "policy_hash"),
                field(&evidence, "policy_hash")
            );
        }
        let saved = fs::read_to_string(dir.join("report.json")).unwrap();
        let saved = parse_json(&saved).unwrap();
        for key in [
            "status",
            "policy_hash",
            "rounds",
            "base",
            "tip",
            "branch",
            "passed",
            "failed",
            "directory",
        ] {
            assert_eq!(saved.get(key).unwrap(), report.get(key).unwrap(), "{key}");
        }
        report
    }
}

fn field<'a>(report: &'a JsonVal, key: &str) -> &'a str {
    report
        .get(key)
        .and_then(JsonVal::as_str)
        .unwrap_or_else(|| panic!("missing {key} in {report:?}"))
}

fn findings(report: &JsonVal, key: &str, expected: &[&str]) {
    let mut names: Vec<_> = report
        .get(key)
        .unwrap()
        .as_arr()
        .unwrap()
        .iter()
        .map(|value| value.as_str().unwrap())
        .collect();
    names.sort_unstable();
    assert_eq!(names, expected, "{report:?}");
}

#[test]
fn audit_reports_committed_findings_without_a_worker_or_branch() {
    let f = Fixture::new();
    let head = f.git(&["rev-parse", "HEAD"]);
    fs::write(f.repo.join("zeta"), "good\n").unwrap();
    let audit = || f.report(f.command().output().unwrap(), "audit", 0);
    let report = audit();
    findings(&report, "failed", &["alpha", "zeta"]);
    findings(&report, "passed", &["compat", "keep"]);
    assert_eq!(field(&report, "base"), head);
    assert_eq!(field(&report, "tip"), head);
    assert_eq!(field(&report, "branch"), "");
    assert_ne!(field(&report, "directory"), field(&audit(), "directory"));
    assert!(f.calls().is_empty());
    assert_eq!(f.git(&["branch", "--format=%(refname:short)"]), "main");
    assert_eq!(f.git(&["status", "--porcelain"]), "?? zeta");
}

#[test]
fn two_serial_fixes_share_one_review_branch_even_with_auto_merge_enabled() {
    let f = Fixture::new();
    let base = f.git(&["rev-parse", "main"]);
    let report = f.report(
        f.execute("fix", "test -f base", &["--jobs", "1"]),
        "verified",
        2,
    );
    assert_eq!(f.calls(), ["zeta", "alpha"]);
    findings(&report, "failed", &[]);
    findings(&report, "passed", &["alpha", "compat", "keep", "zeta"]);
    let branch = field(&report, "branch");
    assert!(!branch.is_empty() && branch != "main");
    assert_eq!(
        f.git(&["branch", "--format=%(refname:short)"])
            .lines()
            .count(),
        2
    );
    assert_eq!(field(&report, "base"), base);
    assert_eq!(
        field(&report, "tip"),
        f.git(&["rev-parse", &format!("refs/heads/{branch}")])
    );
    assert_eq!(f.git(&["merge-base", "main", branch]), base);
    assert_eq!(
        f.git(&["diff", "--name-only", "main", branch]),
        "alpha\nzeta"
    );
    for path in ["zeta", "alpha"] {
        assert_eq!(f.git(&["show", &format!("{branch}:{path}")]), "good");
    }
    assert_eq!(f.git(&["rev-parse", "main"]), base);
    assert_eq!(f.git(&["branch", "--show-current"]), "main");
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[test]
fn a_landed_change_without_progress_stops_dispatch() {
    let f = Fixture::new();
    let report = f.report(f.execute("stall", "test -f base", &[]), "stalled", 1);
    assert_eq!(f.calls(), ["zeta"]);
    findings(&report, "failed", &["alpha", "zeta"]);
    assert_eq!(
        f.git(&["show", &format!("{}:zeta", field(&report, "tip"))]),
        "wrong"
    );
}

#[test]
fn a_new_failure_takes_precedence_over_an_unchanged_failure_count() {
    let f = Fixture::new();
    let report = f.report(f.execute("regress", "test -f base", &[]), "regressed", 1);
    assert_eq!(f.calls(), ["zeta"]);
    findings(&report, "failed", &["alpha", "compat"]);
    findings(&report, "passed", &["keep", "zeta"]);
}

#[test]
fn round_limit_reports_remaining_work_after_rechecking_the_tip() {
    let f = Fixture::new();
    let report = f.report(
        f.execute("fix", "test -f base", &["--max-rounds", "1"]),
        "limit",
        1,
    );
    assert_eq!(f.calls(), ["zeta"]);
    findings(&report, "failed", &["alpha"]);
    findings(&report, "passed", &["compat", "keep", "zeta"]);
}

#[test]
fn green_baseline_verifies_without_dispatch() {
    let f = Fixture::new();
    for path in ["zeta", "alpha"] {
        fs::write(f.repo.join(path), "good\n").unwrap();
    }
    f.git(&["add", "alpha", "zeta"]);
    f.git(&["commit", "-m", "already fixed"]);
    let report = f.report(f.execute("fix", "test -f base", &[]), "verified", 0);
    findings(&report, "failed", &[]);
    findings(&report, "passed", &["alpha", "compat", "keep", "zeta"]);
    assert!(f.calls().is_empty());
}

#[test]
fn broken_preservation_at_head_blocks_dispatch() {
    let f = Fixture::new();
    f.policy("grep -qx changed base");
    let report = f.report(f.execute("fix", "test -f base", &[]), "error", 0);
    findings(&report, "failed", &["alpha", "keep", "zeta"]);
    assert!(field(&report, "error").contains("preservation check keep"));
    assert!(f.calls().is_empty());
}

#[test]
fn failing_project_baseline_blocks_dispatch() {
    let f = Fixture::new();
    let report = f.report(f.execute("fix", "echo gate-ran && exit 1", &[]), "error", 1);
    let log = Path::new(field(&report, "directory")).join("run/base.log");
    assert!(read_control_file(&log).unwrap().contains("gate-ran"));
    assert!(field(&report, "error").contains("baseline"));
    assert!(f.calls().is_empty());
}

#[test]
fn out_of_scope_write_cannot_land_even_alongside_a_fix() {
    let f = Fixture::new();
    let out = f.execute("escape", "test -f base", &[]);
    assert!(!out.status.success(), "{out:?}");
    assert_eq!(f.calls(), ["zeta"]);
    assert_eq!(
        f.git(&["log", "--branches", "--format=%H", "--", "extra", "zeta"]),
        ""
    );
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[test]
fn execute_requires_explicit_runner_and_rejects_ambiguous_options() {
    let f = Fixture::new();
    let out = f
        .command()
        .args(["--execute", "--test", "true"])
        .output()
        .unwrap();
    assert!(!out.status.success(), "{out:?}");
    for flags in [
        &["--jobs", "0"][..],
        &["--jobs", "17"],
        &["--max-rounds", "101"],
        &["--jobs", "1", "--jobs", "2"],
        &["--auto-merge"],
    ] {
        let out = f.execute("fix", "true", flags);
        assert!(!out.status.success(), "{flags:?} {out:?}");
    }
    assert!(f.calls().is_empty());
}

#[test]
fn green_policy_cannot_mask_a_broken_project_gate() {
    let f = Fixture::new();
    for path in ["zeta", "alpha"] {
        fs::write(f.repo.join(path), "good\n").unwrap();
    }
    f.git(&["add", "alpha", "zeta"]);
    f.git(&["commit", "-m", "checks pass"]);
    let report = f.report(f.execute("fix", "exit 7", &[]), "error", 0);
    assert!(field(&report, "error").contains("project"));
    assert!(f.calls().is_empty());
    assert_eq!(f.git(&["branch", "--format=%(refname:short)"]), "main");
}

#[test]
fn a_broken_probe_cannot_be_assigned_as_work() {
    let f = Fixture::new();
    f.policy("exit 2");
    let report = f.report(f.execute("fix", "test -f base", &[]), "error", 0);
    findings(&report, "errors", &["keep"]);
    assert!(field(&report, "error").contains("keep"));
    assert!(f.calls().is_empty());
}

#[test]
fn campaign_deadline_bounds_the_audit_before_dispatch() {
    let f = Fixture::new();
    f.policy("sleep 20");
    let policy = f.root.join("policy.json");
    let data = fs::read_to_string(&policy)
        .unwrap()
        .replacen('{', "{\"timeout_s\":2,", 1);
    fs::write(policy, data).unwrap();
    let start = std::time::Instant::now();
    f.report(f.execute("fix", "test -f base", &[]), "error", 0);
    assert!(start.elapsed().as_secs() < 15);
    assert!(f.calls().is_empty());
}

#[test]
fn policy_drift_during_the_audit_stops_before_writing_a_branch() {
    let f = Fixture::new();
    // Simulate an operator changing the policy, keeping the probe read-only.
    f.policy("sleep 1");
    let mut cmd = f.execution("fix", "test -f base", &[]);
    let mut child = cmd
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let start = std::time::Instant::now();
    while !f.campaigns().any(|p| p.join("goal-check-1.log").is_file()) {
        assert!(child.try_wait().unwrap().is_none());
        assert!(start.elapsed().as_secs() < 20);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    f.policy("true");
    let report = f.report(child.wait_with_output().unwrap(), "error", 0);
    assert!(field(&report, "error").contains("policy"));
    assert!(f.calls().is_empty());
    assert_eq!(f.git(&["branch", "--format=%(refname:short)"]), "main");
}

#[test]
fn a_campaign_with_unpriced_work_cannot_spend_a_second_round_under_a_cap() {
    let f = Fixture::new();
    let report = f.report(
        f.execute("fix", "test -f base", &["--max-cost-usd", "1"]),
        "error",
        1,
    );
    assert_eq!(report.get("cost_usd"), Some(&JsonVal::Null));
    assert!(field(&report, "error").contains("cost"));
    assert_eq!(f.calls(), ["zeta"]);
}

#[test]
fn a_partial_fix_can_retry_with_only_explicitly_shared_diagnostics() {
    let f = Fixture::new();
    let policy = format!(
        r#"{{
        "repository":"{}", "work_paths":["zeta"],"repair_paths":["zeta"],
        "checks":[
            {{"name":"starts","paths":["zeta"],"preserve":false,"command":"test -s zeta"}},
            {{"name":"ends","paths":["zeta"],"preserve":false,"feedback":true,"command":"test -s zeta && grep -qx good zeta || {{ echo shared-note; exit 1; }}"}},
            {{"name":"content","paths":["zeta"],"preserve":false,"command":"test -s zeta && grep -qx good zeta || {{ echo private-note; exit 1; }}"}}
        ]
    }}"#,
        json_escape(f.repo.to_str().unwrap())
    );
    fs::write(f.root.join("policy.json"), policy).unwrap();
    fs::write(
        f.root.join("runner.sh"),
        r#"set -eu
prompt=$(cat)
case "$prompt" in *private-note*) exit 10;; esac
if test -s zeta; then
    case "$prompt" in *shared-note*) echo good >zeta;; *) exit 11;; esac
else
    echo partial >zeta
fi
echo '{"total_cost_usd":0.03}'
"#,
    )
    .unwrap();
    let report = f.report(
        f.execute(
            "fix",
            "test -f base",
            &["--jobs", "3", "--max-cost-usd", "1"],
        ),
        "verified",
        2,
    );
    let changes = report.get("history").unwrap().as_arr().unwrap();
    assert_eq!(changes.len(), 2);
    findings(&changes[0], "before", &["content", "ends", "starts"]);
    findings(&changes[0], "after", &["content", "ends"]);
    findings(&changes[1], "after", &[]);
    assert_eq!(report.get("cost_usd").unwrap().as_f64(), Some(0.06));
}

#[test]
fn interrupting_round_two_keeps_the_checked_prefix_for_review() {
    use std::process::Stdio;
    use std::time::{Duration, Instant};
    let f = Fixture::new();
    let base = f.git(&["rev-parse", "main"]);
    fs::write(
        f.root.join("runner.sh"),
        r#"set -eu
cat >/dev/null
if test -s zeta; then
    echo started
    exec sleep 60
fi
echo good >zeta
"#,
    )
    .unwrap();
    let mut child = f
        .execution("stop", "test -s base", &[])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !f.campaigns().any(|dir| {
        read_control_file(&dir.join("round-2/agent-1/agent.log"))
            .is_some_and(|s| s.contains("started"))
    }) {
        assert!(
            child.try_wait().unwrap().is_none(),
            "campaign ended before the second worker started"
        );
        if start.elapsed() > Duration::from_secs(45) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("timeout waiting for second worker");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    let output = child.wait_with_output().unwrap();
    assert!(!output.status.success(), "{output:?}");
    let runs = f.root.join("home/improvements");
    let dir = fs::read_dir(runs).unwrap().next().unwrap().unwrap().path();
    let report = parse_json(&fs::read_to_string(dir.join("report.json")).unwrap()).unwrap();
    assert!(
        matches!(field(&report, "status"), "incomplete" | "error"),
        "{report:?}"
    );
    let history = report.get("history").unwrap().as_arr().unwrap();
    assert_eq!(history.len(), 1, "{report:?}");
    let checked = field(&history[0], "tip");
    assert_eq!(f.git(&["rev-parse", field(&report, "branch")]), checked);
    assert_eq!(f.git(&["show", &format!("{checked}:zeta")]), "good");
    assert_eq!(f.git(&["rev-parse", "main"]), base);
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}
