//! A new CLI process takes over from the same local ID. The fixture runner
//! counts each dispatch outside the checkout, including unsuccessful ones.
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use swarm_queue::process::git_command;

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
}
fn output(o: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&o.stdout),
        String::from_utf8_lossy(&o.stderr)
    )
}
fn ok(o: Output) -> String {
    assert!(o.status.success(), "{}", output(&o));
    String::from_utf8(o.stdout).unwrap()
}
impl Fixture {
    fn new() -> Self {
        static ID: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "goal-session-{}-{}",
            std::process::id(),
            ID.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let f = Self { root, repo };
        f.git(&["init", "-b", "main"]);
        fs::write(f.repo.join("base"), "original\n").unwrap();
        f.git(&["add", "base"]);
        f.git(&["commit", "-m", "base"]);
        fs::write(f.repo.join("personal"), "untouched").unwrap();
        fs::write(
            f.root.join("runner.sh"),
            r#"set -eu
input=$(cat)
dir=$(dirname "$0")
case "$input" in
  *"Correct the failed combined result"*)
    echo repair >> "$dir/calls"
    case "$input" in *"expected correct output"*) ;; *) exit 9;; esac
    grep -qx wrong out
    echo correct > out
    case "$MODE" in
        forbidden) echo unapproved > extra ;;
        regress) echo changed > base ;;
        repeat) echo wrong-again > out ;;
    esac ;;
  *"first fixture worker"*)
    echo first >> "$dir/calls"
    echo wrong > out ;;
  *"second fixture worker"*)
    echo second >> "$dir/calls"
    if [ "$MODE" = pause ]; then touch "$dir/paused"; sleep 60; fi
    if [ "$MODE" = partial ] && [ ! -f "$dir/failed" ]; then touch "$dir/failed"; exit 8; fi
    echo docs > readme ;;
  *)
    echo plan >> "$dir/calls"
    cat <<'PLAN'
=== TASK: implement ===
first fixture worker
=== TASK: docs ===
---
depends_on: [implement]
---
second fixture worker
PLAN
    ;;
esac
"#,
        )
        .unwrap();
        f.policy("test -f out && grep -qx correct out", r#"["out"]"#);
        f
    }

    fn policy(&self, check: &str, paths: &str) {
        let policy = format!(
            r#"{{
            "repository":"{}",
            "checks":[
                {{"name":"export","example":"expected correct output","command":"{check}","preserve":false}},
                {{"name":"unchanged","command":"grep -qx original base","preserve":true}}
            ],
            "repair_paths":{paths}
        }}"#,
            self.repo.display()
        );
        fs::write(self.root.join("policy.json"), policy).unwrap();
    }
    fn git(&self, args: &[&str]) -> String {
        ok(git_command(&self.repo).args(args).output().unwrap())
            .trim()
            .into()
    }
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_swarm"));
        c.current_dir(&self.repo)
            .env("SWARM_HOME", self.root.join("home"))
            .env("MODE", "normal");
        c
    }
    fn start(&self, mode: &str) -> Output {
        self.goal_cmd(mode).output().unwrap()
    }
    fn goal_cmd(&self, mode: &str) -> Command {
        let mut cmd = self.cmd();
        cmd.args([
            "goal",
            "implement export",
            ".",
            "--execute",
            "--test",
            "test -f base",
            "--json",
            "--policy",
        ])
        .arg(self.root.join("policy.json"))
        .args(["--", "sh"])
        .arg(self.root.join("runner.sh"))
        .env("MODE", mode);
        cmd
    }
    fn mcp(&self, tool: &str, extra: &str) -> String {
        let mut server = self
            .cmd()
            .args(["mcp", "--data-dir"])
            .arg(self.root.join("mcp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(server.stdin.take().unwrap(),r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":{{"run_dir":"{}"{extra}}}}}}}"#,self.id()).unwrap();
        ok(server.wait_with_output().unwrap())
    }
    fn id(&self) -> String {
        fs::read_dir(self.root.join("home/goals"))
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .file_name()
            .into_string()
            .unwrap()
    }
    fn attempt(&self, name: &str) -> PathBuf {
        self.root.join("home/goals").join(self.id()).join(name)
    }
    fn calls(&self) -> String {
        fs::read_to_string(self.root.join("calls")).unwrap_or_default()
    }
    fn resume(&self) -> Output {
        self.cmd().args(["resume", &self.id()]).output().unwrap()
    }
    fn inspect(&self) -> String {
        ok(self
            .cmd()
            .args(["inspect", ".", "--run", &self.id(), "--json"])
            .output()
            .unwrap())
    }
    fn review_file(&self, path: &str) -> String {
        self.git(&["show", &format!("swarm/{}:{path}", self.id())])
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn one_scoped_correction_persists_and_reverification_dispatches_nothing() {
    let f = Fixture::new();
    let result = ok(f.start("normal"));
    swarm_queue::json::parse_json(&result).unwrap();
    assert!(result.contains(r#""goal_verdict":"verified""#), "{result}");
    assert_eq!(f.calls(), "plan\nfirst\nsecond\nrepair\n");
    assert_eq!(f.review_file("out"), "correct");
    assert_eq!(f.review_file("readme"), "docs");
    assert_eq!(f.git(&["status", "--porcelain"]), "?? personal");
    assert_eq!(
        fs::read_to_string(f.repo.join("personal")).unwrap(),
        "untouched"
    );
    assert_eq!(f.git(&["branch", "--show-current"]), "main");
    assert_eq!(f.git(&["branch", "--list", "swarm/*"]).lines().count(), 1);
    let pr = ok(f.cmd().args(["pr", &f.id()]).output().unwrap());
    assert!(
        pr.contains("Goal verdict** · verified") && pr.contains("unchanged"),
        "{pr}"
    );
    fs::remove_file(f.attempt("repair/goal-checks.json")).unwrap();
    let info = f.inspect();
    assert!(info.contains(r#""next_action":"verify""#), "{info}");
    ok(f.resume());
    ok(f.resume());
    let info = f.inspect();
    assert!(info.contains(r#""next_action":"review_branch""#), "{info}");
    let status = f.mcp("swarm_status", "");
    assert!(
        status.contains(r#""goal_verdict":"verified""#)
            && status.contains(r#""next_action":"review_branch""#),
        "{status}"
    );
    assert!(f
        .mcp("swarm_resume", r#","auto_merge":true"#)
        .contains("branch-only"));
    assert_eq!(f.calls(), "plan\nfirst\nsecond\nrepair\n");
}

#[test]
fn a_signal_preserves_the_landed_prefix_and_another_process_can_finish_by_id() {
    let f = Fixture::new();
    let mut child = f
        .goal_cmd("pause")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !f.root.join("paused").is_file() {
        if child.try_wait().unwrap().is_some() || start.elapsed() > Duration::from_secs(40) {
            let _ = child.kill();
            panic!("{}", output(&child.wait_with_output().unwrap()));
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(output(&f.resume()).contains("is active"));
    ok(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .output()
        .unwrap());
    let ended = child.wait_with_output().unwrap();
    assert!(!ended.status.success(), "{}", output(&ended));
    let info = f.inspect();
    assert!(info.contains("resume_pending"), "{} {info}", output(&ended));
    let response = f.mcp("swarm_resume", "");
    assert!(response.contains(r#""pid":"#), "{response}");
    let start = Instant::now();
    while !f.attempt("repair/goal-checks.json").exists() {
        assert!(
            start.elapsed() < Duration::from_secs(50),
            "{response} {}",
            f.inspect()
        );
        std::thread::sleep(Duration::from_millis(80));
    }
    let status = f.mcp("swarm_status", "");
    assert!(status.contains(r#""goal_verdict":"verified""#), "{status}");
    assert_eq!(f.calls(), "plan\nfirst\nsecond\nsecond\nrepair\n");
}

#[test]
fn resume_only_unfinished_slots_and_keep_the_first_commit() {
    let f = Fixture::new();
    let result = f.start("partial");
    assert!(!result.status.success(), "{}", output(&result));
    let info = f.inspect();
    assert!(
        info.contains(r#""next_action":"resume_pending""#),
        "{} {info}",
        output(&result)
    );
    let branch = format!("swarm/{}", f.id());
    let tip = f.git(&["rev-parse", &branch]);
    ok(f.resume());
    f.git(&["merge-base", "--is-ancestor", &tip, &branch]);
    assert_eq!(f.review_file("out"), "correct");
    assert_eq!(f.calls(), "plan\nfirst\nsecond\nsecond\nrepair\n");
    ok(f.resume());
    assert_eq!(f.calls(), "plan\nfirst\nsecond\nsecond\nrepair\n");
}

#[test]
fn stop_on_policy_or_git_drift_before_dispatch() {
    let f = Fixture::new();
    assert!(!f.start("partial").status.success());
    let before = f.calls();
    f.policy("true", "[]");
    assert!(output(&f.resume()).contains("policy changed"));
    f.policy("test -f out && grep -qx correct out", r#"["out"]"#);
    f.git(&["branch", "-f", &format!("swarm/{}", f.id()), "HEAD"]);
    assert!(output(&f.resume()).contains("changed"));
    f.git(&["commit", "--allow-empty", "-m", "moving target"]);
    assert!(output(&f.resume()).contains("target changed"));
    assert_eq!(f.calls(), before);
}

#[test]
fn already_satisfied_skips_models_and_broken_checks_stop() {
    let f = Fixture::new();
    f.policy("grep -qx original base", "[]");
    ok(f.start("normal"));
    assert!(f.inspect().contains(r#""goal_verdict":"verified""#));
    assert_eq!(f.calls(), "");
    let f = Fixture::new();
    f.policy("exit 2", "[]");
    assert!(output(&f.start("normal")).contains("baseline check error"));
    assert_eq!(f.calls(), "");
}

#[test]
fn out_of_scope_edits_never_land_and_a_second_failure_cannot_authorize_another_worker() {
    for mode in ["forbidden", "repeat", "regress"] {
        let f = Fixture::new();
        if mode == "regress" {
            f.policy("test -f out && grep -qx correct out", r#"["out","base"]"#);
        }
        let result = f.start(mode);
        assert!(!result.status.success(), "{}", output(&result));
        assert_eq!(
            f.calls(),
            "plan\nfirst\nsecond\nrepair\n",
            "{}",
            output(&result)
        );
        if mode == "forbidden" {
            assert_eq!(f.review_file("out"), "wrong");
            assert!(f
                .inspect()
                .contains("out-of-scope file or mode change: extra"));
        } else {
            let info = f.inspect();
            assert!(info.contains(r#""goal_verdict":"failed""#), "{info}");
        }
        assert!(!f.resume().status.success());
        assert_eq!(f.calls(), "plan\nfirst\nsecond\nrepair\n");
    }
}

#[test]
fn no_repair_without_paths_and_no_dispatch_after_a_broken_check() {
    for (command, verdict, paths) in [
        ("test -f out && grep -qx correct out", "failed", "[]"),
        (
            "if test -f out; then exit 2; else exit 1; fi",
            "unverified",
            r#"["out"]"#,
        ),
    ] {
        let f = Fixture::new();
        f.policy(command, paths);
        let result = f.start("normal");
        assert!(!result.status.success());
        let info = f.inspect();
        assert!(
            info.contains(&format!(r#""goal_verdict":"{verdict}""#)),
            "{info}"
        );
        assert!(info.contains(r#""next_action":"stop""#), "{info}");
        assert!(!f.resume().status.success());
        assert_eq!(f.calls(), "plan\nfirst\nsecond\n");
    }
}

#[test]
fn lost_attempt_or_mismatched_evidence_cannot_reauthorize_repair() {
    let f = Fixture::new();
    ok(f.start("normal"));
    let before = f.calls();
    let proof = f.attempt("repair/goal-checks.json");
    let raw = fs::read_to_string(&proof).unwrap();
    let sha = f.git(&["rev-parse", &format!("swarm/{}", f.id())]);
    fs::write(&proof, raw.replace(&sha, &"a".repeat(40))).unwrap();
    assert!(output(&f.resume()).contains("inconsistent goal check evidence"));
    fs::rename(f.attempt("repair"), f.root.join("archived")).unwrap();
    assert!(output(&f.resume()).contains("missing or redirected goal attempt"));
    assert_eq!(f.calls(), before);
}

impl Fixture {
    fn scoped(&self, work: &str, repair: &str, check: &str, runner: &str, test: &str) -> Command {
        self.scoped_with_options(work, repair, check, runner, test, &[])
    }

    fn scoped_with_options(
        &self,
        work: &str,
        repair: &str,
        check: &str,
        runner: &str,
        test: &str,
        options: &[&str],
    ) -> Command {
        let policy = format!(
            r#"{{
            "repository":"{}","work_paths":{work},"repair_paths":{repair},
            "checks":[{{"name":"goal","command":"{check}","preserve":false}}]
        }}"#,
            self.repo.display()
        );
        fs::write(self.root.join("policy.json"), policy).unwrap();
        fs::write(
            self.root.join("runner.sh"),
            format!("set -eu\ndir=$(dirname \"$0\")\ninput=$(cat)\n{runner}\n"),
        )
        .unwrap();
        let mut cmd = self.cmd();
        cmd.args(["goal", "implement export", ".", "--policy"])
            .arg(self.root.join("policy.json"))
            .args(options)
            .args([
                "--jobs",
                "1",
                "--execute",
                "--json",
                "--test",
                test,
                "--",
                "sh",
            ])
            .arg(self.root.join("runner.sh"));
        cmd
    }
}

#[test]
fn scoped_goal_defaults_to_one_worker_even_for_multiple_files() {
    let f = Fixture::new();
    let runner = r#"
echo dispatch >> "$dir/calls"
case "$input" in
 *'You are the planner'*) exit 8 ;;
 *'implement export'*'Project checks'*'Edit scope'*) ;;
 *) exit 9 ;;
esac
test "$SWARM_WORK_PATHS" = '["out","readme"]'
echo correct > out
echo guide > readme"#;
    let mut cmd = f.scoped(
        r#"["out","readme"]"#,
        "[]",
        "test -f out && grep -qx correct out && grep -qx guide readme",
        runner,
        "test -f base",
    );
    let result = ok(cmd.output().unwrap());
    assert_eq!(f.calls(), "dispatch\n");
    assert!(
        result.contains(r#""task_paths":[["out","readme"]]"#),
        "{result}"
    );
    assert!(result.contains(r#""goal_verdict":"verified""#), "{result}");
}

#[test]
fn assigned_files_filter_peer_edits_before_merging_and_refuse_foreign_paths() {
    let f = Fixture::new();
    let runner = r#"
case "$input" in
 *'You are the planner'*)
    case "$input" in *'# Repository'*) exit 8 ;; esac
    case "$input" in *'Permitted files'*'out'*'readme'*) ;; *) exit 9 ;; esac
    cat <<'PLAN'
=== TASK: first ===
Write the export.
Target files:
- out
=== TASK: second ===
Write the guide.
Target files:
- readme
PLAN
    ;;
 *'implement export'*'Write the export.'*) test "$SWARM_WORK_PATHS" = '["out"]'; echo correct > out; echo duplicate > readme ;;
 *'implement export'*'Write the guide.'*) test "$SWARM_WORK_PATHS" = '["readme"]'; echo duplicate > out; echo guide > readme ;;
 *) exit 9 ;;
esac"#;
    let mut cmd = f.scoped_with_options(
        r#"["out","readme"]"#,
        "[]",
        "test -f out && grep -qx correct out && grep -qx guide readme",
        runner,
        "test -f base && ! grep -qs duplicate out readme",
        &["--max-tasks", "2"],
    );
    let result = ok(cmd.output().unwrap());
    assert!(
        result.contains(r#""task_paths":[["out"],["readme"]]"#),
        "{result}"
    );
    assert_eq!(f.review_file("out"), "correct");
    assert_eq!(f.review_file("readme"), "guide");
    let f = Fixture::new();
    let marker = f.root.join("leaked");
    let test = format!("if test -f extra; then touch {}; fi", marker.display());
    let result = f
        .scoped(
            r#"["out"]"#,
            "[]",
            "test -f out",
            "echo wrong > extra; echo correct > out",
            &test,
        )
        .output()
        .unwrap();
    assert!(!result.status.success(), "{}", output(&result));
    assert!(!marker.exists());
    let info = f.inspect();
    assert!(
        info.contains("out-of-scope file or mode change: extra"),
        "{info}"
    );
    assert!(info.contains(r#""next_action":"stop""#), "{info}");
    assert_eq!(
        f.git(&["diff", "--name-only", "HEAD", &format!("swarm/{}", f.id())]),
        ""
    );
}

#[test]
fn overlap_collapses_to_one_direct_worker_and_preserves_original_goal() {
    let f = Fixture::new();
    let runner = r#"
case "$input" in
 *'You are the planner'*)
  echo plan >> "$dir/calls"
  printf '%s\n' '=== TASK: one ===' 'Target files:' '- out' '=== TASK: two ===' 'Target files:' '- out' '- readme' ;;
 *'implement export'*)
  echo direct >> "$dir/calls"
  test "$SWARM_WORK_PATHS" = '["out","readme"]'
  touch out readme ;;
 *) exit 9 ;;
esac"#;
    let mut cmd = f.scoped_with_options(
        r#"["out","readme"]"#,
        "[]",
        "test -f out && test -f readme",
        runner,
        "test -f base",
        &["--max-tasks", "2"],
    );
    ok(cmd.output().unwrap());
    assert_eq!(f.calls(), "plan\ndirect\n");
}

#[test]
fn failed_gate_context_reaches_retry_and_one_authorized_repair() {
    let f = Fixture::new();
    let runner = r#"
case "$input" in
 *'You are the planner'*) exit 8 ;;
 *'Correct the failed combined result'*'expected first line to match'*)
    echo repair >> "$dir/calls"; echo correct > out ;;
 *'expected first line to match'*)
    grep -qx wrong out
    echo retry >> "$dir/calls"; echo wrong > out ;;
 *) echo direct >> "$dir/calls"; echo wrong > out ;;
esac"#;
    let mut cmd = f.scoped(
        r#"["out"]"#,
        r#"["out"]"#,
        "test -f out && grep -qx correct out",
        runner,
        "test ! -f out || grep -qx correct out || { echo 'expected first line to match'; exit 1; }",
    );
    let result = cmd.output().unwrap();
    assert!(!result.status.success(), "{}", output(&result));
    assert_eq!(f.calls(), "direct\n");
    ok(f.resume());
    assert_eq!(f.calls(), "direct\nretry\nrepair\n");
    assert_eq!(f.review_file("out"), "correct");
    assert!(f.inspect().contains(r#""goal_verdict":"verified""#));
}

#[test]
fn scoped_retry_corrects_the_saved_patch_and_keeps_its_other_edits() {
    let f = Fixture::new();
    let mut cmd = f.scoped(
        r#"["base","out"]"#,
        "[]",
        "test -f out && grep -qx correct out && grep -qx kept base",
        r#"
if test -f "$dir/calls"; then
    grep -qx wrong out && grep -qx kept base || exit 9
    echo retry >> "$dir/calls"
    echo correct > out
else
    echo first >> "$dir/calls"
    echo kept > base
    echo wrong > out
fi"#,
        "test ! -f out || grep -qx correct out",
    );
    assert!(!cmd.output().unwrap().status.success());
    // A cherry-pick with a different committer time can have a different
    // commit ID from the packaged submission but the same tree and parent.
    let store = f.attempt("run/objects.git");
    let saved = "refs/swarm/submitted/agent-1";
    let repackaged = ok(git_command(&store)
        .args([
            "commit-tree",
            &format!("{saved}^{{tree}}"),
            "-p",
            &f.git(&["rev-parse", "HEAD"]),
            "-m",
            "same edits",
        ])
        .output()
        .unwrap());
    ok(git_command(&store)
        .args(["update-ref", saved, repackaged.trim()])
        .output()
        .unwrap());
    let resumed = f.resume();
    assert!(
        output(&resumed).contains("restored failed agent-1 patch"),
        "{}",
        output(&resumed)
    );
    ok(resumed);
    assert_eq!(f.calls(), "first\nretry\n");
    assert_eq!(f.review_file("base"), "kept");
    assert_eq!(f.review_file("out"), "correct");
}

#[test]
fn oversized_failed_submission_restarts_without_restoring_a_partial_patch() {
    let f = Fixture::new();
    let mut cmd = f.scoped(
        r#"["base","out"]"#,
        "[]",
        "test -f out && grep -qx correct out",
        r#"
if test -f "$dir/calls"; then
    grep -qx original base
    test ! -e out
    echo correct > out
else
    echo first >> "$dir/calls"
    echo changed > base
    dd if=/dev/zero of=out bs=1048576 count=8
fi"#,
        "grep -qx original base",
    );
    assert!(!cmd.output().unwrap().status.success());
    ok(f.resume());
    assert_eq!(f.review_file("base"), "original");
    assert_eq!(f.review_file("out"), "correct");
}

#[test]
fn scoped_retry_refuses_a_substituted_failed_commit_before_dispatch() {
    let f = Fixture::new();
    let mut cmd = f.scoped(
        r#"["out"]"#,
        "[]",
        "test -f out",
        r#"echo worker >> "$dir/calls"; echo wrong > out"#,
        "test ! -f out",
    );
    assert!(!cmd.output().unwrap().status.success());
    let base = f.git(&["rev-parse", "HEAD"]);
    ok(git_command(&f.attempt("run/objects.git"))
        .args(["update-ref", "refs/swarm/submitted/agent-1", &base])
        .output()
        .unwrap());
    assert!(!f.resume().status.success());
    assert_eq!(f.calls(), "worker\n");
    assert_eq!(f.git(&["rev-parse", &format!("swarm/{}", f.id())]), base);
}

#[test]
fn interrupted_submission_is_retested_without_redispatch() {
    let f = Fixture::new();
    let marker = f.root.join("gate");
    let test = format!(
        "if test -f out; then echo gate >> {0}; if test ! -e {0}.resume; then sleep 60; fi; fi",
        marker.display()
    );
    let mut child = f
        .scoped(
            r#"["out"]"#,
            "[]",
            "test -f out && grep -qx correct out",
            r#"echo direct >> "$dir/calls"; echo correct > out"#,
            &test,
        )
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !marker.exists() {
        if child.try_wait().unwrap().is_some() || start.elapsed() > Duration::from_secs(40) {
            let _ = child.kill();
            panic!("{}", output(&child.wait_with_output().unwrap()));
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    ok(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .output()
        .unwrap());
    let ended = child.wait_with_output().unwrap();
    assert!(!ended.status.success(), "{}", output(&ended));
    assert!(f.inspect().contains("resume_pending"));
    assert_eq!(
        f.git(&["diff", "--name-only", "HEAD", &format!("swarm/{}", f.id())]),
        ""
    );
    fs::write(marker.with_extension("resume"), "").unwrap();
    let resumed = f.resume();
    assert!(
        output(&resumed).contains("without redispatch"),
        "{}",
        output(&resumed)
    );
    ok(resumed);
    assert_eq!(fs::read_to_string(marker).unwrap(), "gate\ngate\n");
    assert_eq!(f.calls(), "direct\n");
    assert_eq!(f.review_file("out"), "correct");
}

#[test]
fn a_retry_cannot_widen_repair_authority_or_mark_pending_work_verified() {
    for (repair, check) in [
        ("[]", "test -f out"),
        (r#"["out"]"#, "test -f out || test -f check-passed"),
    ] {
        let f = Fixture::new();
        let runner = r#"
echo worker >> "$dir/calls"
echo attempt > out
"#;
        // The second variant deliberately turns the named check green outside
        // the candidate. No pending task may be inferred complete from that.
        let marker = f.root.join("check-passed");
        let check = check.replace("check-passed", marker.to_str().unwrap());
        let mut cmd = f.scoped(r#"["out"]"#, repair, &check, runner, "test ! -f out");
        assert!(!cmd.output().unwrap().status.success());
        fs::write(marker, "").unwrap();
        assert!(!f.resume().status.success());
        assert!(!f.resume().status.success());
        assert_eq!(f.calls(), "worker\nworker\n");
        let info = f.inspect();
        assert!(info.contains(r#""goal_verdict":"unverified""#), "{info}");
        assert!(info.contains(r#""next_action":"stop""#), "{info}");
        assert!(!f.attempt("repair.started").exists());
    }
}

#[test]
fn altered_assignments_stop_before_worker_dispatch() {
    let f = Fixture::new();
    let mut cmd = f.scoped(
        r#"["out"]"#,
        "[]",
        "test -f out",
        r#"echo worker >> "$dir/calls"; exit 8"#,
        "test -f base",
    );
    assert!(!cmd.output().unwrap().status.success());
    let path = f.attempt("session.json");
    let session = fs::read_to_string(&path).unwrap();
    let altered = session.replace(r#""task_paths":[["out"]]"#, r#""task_paths":[["base"]]"#);
    assert_ne!(session, altered);
    fs::write(path, altered).unwrap();
    let result = f.resume();
    assert!(!result.status.success());
    assert!(
        output(&result).contains("work_paths"),
        "{}",
        output(&result)
    );
    assert_eq!(f.calls(), "worker\n");
}

#[test]
fn a_verified_goal_stays_verified_while_its_branch_is_reviewed_and_merged() {
    let f = Fixture::new();
    let result = ok(f.start("normal"));
    assert!(result.contains(r#""goal_verdict":"verified""#), "{result}");
    let branch = format!("swarm/{}", f.id());
    let tip = f.git(&["rev-parse", &branch]);
    let verified = |step: &str| {
        let info = f.inspect();
        assert!(
            info.contains(r#""goal_verdict":"verified""#)
                && info.contains(r#""next_action":"review_branch""#),
            "{step}: {info}"
        );
        info
    };

    // Each step of an ordinary review used to turn the report into
    // `unverified` with next action `stop`.
    f.git(&[
        "commit",
        "--allow-empty",
        "-m",
        "unrelated work on the target",
    ]);
    let info = verified("commit on the target");
    assert!(info.contains("goal target changed"), "{info}");
    f.git(&["switch", "-q", &branch]);
    verified("goal branch checked out");
    f.git(&["switch", "-q", "main"]);

    // The evidence is about one commit. A branch that names another is not it.
    f.git(&["branch", "-f", &branch, "main"]);
    let info = f.inspect();
    assert!(info.contains(r#""goal_verdict":"unverified""#), "{info}");
    assert!(
        info.contains("no longer names the checked commit"),
        "{info}"
    );
    f.git(&["branch", "-f", &branch, &tip]);

    f.git(&["merge", "-q", "--no-edit", &branch]);
    verified("merged");
    let pr = ok(f.cmd().args(["pr", &f.id()]).output().unwrap());
    assert!(pr.contains("Goal verdict** · verified"), "{pr}");
    f.git(&["branch", "-D", &branch]);
    verified("goal branch deleted after the merge");

    // Reporting is not dispatch: a resume still refuses a moved target.
    let before = f.calls();
    assert!(output(&f.resume()).contains("target changed"));
    assert_eq!(f.calls(), before);

    // A changed policy changes what the checks mean.
    f.policy("true", "[]");
    let info = f.inspect();
    assert!(info.contains(r#""goal_verdict":"unverified""#), "{info}");
    assert!(info.contains("policy changed"), "{info}");
}

#[test]
fn check_logs_are_shared_only_when_authorized_and_only_on_mismatch() {
    for share in [false, true] {
        let f = Fixture::new();
        let mut cmd = f.scoped(
            r#"["out"]"#,
            r#"["out"]"#,
            "test -f out && grep -qx correct out || { echo expected-marker; exit 1; }",
            r#"
case "$input" in
 *"Correct the failed combined result"*)
    case "$input" in
      *expected-marker*) echo included >> "$dir/calls" ;;
      *) echo omitted >> "$dir/calls" ;;
    esac
    echo correct > out ;;
 *) echo wrong > out ;;
esac"#,
            "test -f base",
        );
        if share {
            let path = f.root.join("policy.json");
            let raw = fs::read_to_string(&path)
                .unwrap()
                .replace(r#""preserve":false"#, r#""preserve":false,"feedback":true"#);
            fs::write(path, raw).unwrap();
        }
        ok(cmd.output().unwrap());
        assert_eq!(f.calls(), if share { "included\n" } else { "omitted\n" });
    }
}

#[test]
fn mapped_checks_partition_only_failing_work_and_verify_together() {
    let f = Fixture::new();
    let policy = format!(
        r#"{{
        "repository":"{}", "work_paths":["a","b","c","d","base"],
        "checks":[
            {{"name":"a","command":"test -f a","preserve":false,"paths":["a"]}},
            {{"name":"pair","command":"test -f a && test -f b","preserve":false,"paths":["a","b"]}},
            {{"name":"c","command":"test -f c","preserve":false,"paths":["c"]}},
            {{"name":"d","command":"test -f d","preserve":false,"paths":["d"]}},
            {{"name":"done","command":"test -f base","preserve":false,"paths":["base"]}},
            {{"name":"keep","command":"grep -qx original base","preserve":true}}
        ]
    }}"#,
        f.repo.display()
    );
    let path = f.root.join("policy.json");
    fs::write(&path, policy).unwrap();
    fs::write(
        f.root.join("runner.sh"),
        r#"set -eu
input=$(cat)
echo "$SWARM_WORK_PATHS" >> "$(dirname "$0")/calls"
case "$input" in *"Preserve keep"*) ;; *) exit 9 ;; esac
case "$SWARM_WORK_PATHS" in
    '["a","b"]') echo a > a; echo b > b ;;
    '["c"]') echo c > c ;;
    '["d"]') echo d > d ;;
    *) exit 8 ;;
esac"#,
    )
    .unwrap();
    let result = ok(f
        .cmd()
        .args([
            "goal",
            "implement backlog",
            ".",
            "--execute",
            "--json",
            "--test",
            "test -f base",
            "--jobs",
            "3",
            "--policy",
        ])
        .arg(path)
        .args(["--", "sh"])
        .arg(f.root.join("runner.sh"))
        .output()
        .unwrap());
    assert!(result.contains("verified"), "{result}");
    assert_eq!(f.calls().lines().count(), 3);
    let tip = format!("swarm/{}", f.id());
    assert_eq!(f.git(&["diff", "--name-only", "main", &tip]), "a\nb\nc\nd");
    ok(f.resume());
    assert_eq!(f.calls().lines().count(), 3);
    let saved = f.attempt("session.json");
    let text = fs::read_to_string(&saved).unwrap();
    let changed = text.replace("[\"a\",\"b\"]", "[\"a\",\"base\"]");
    assert_ne!(text, changed);
    fs::write(saved, changed).unwrap();
    assert!(!f.resume().status.success());
    assert_eq!(f.calls().lines().count(), 3);
}

#[test]
fn suite_maps_results_by_name_and_rechecks_the_branch_once() {
    let f = Fixture::new();
    let path = f.root.join("suite.sh");
    fs::write(
        &path,
        r#"set -eu
echo run >> "$(dirname "$0")/suite-runs"
echo diagnostic >&2
grep -qx original base || exit 2
echo '{"id":"keep","outcome":"pass"}'
if test -f out && grep -qx correct out; then
    echo '{"id":"export","outcome":"pass"}'
else
    echo '{"id":"export","outcome":"fail"}'
    exit 1
fi"#,
    )
    .unwrap();
    fs::write(
        f.root.join("policy.json"),
        format!(
            r#"{{
        "repository":"{}", "work_paths":["out","base"],"suite":"sh '{}'",
        "checks":[{{"name":"export","paths":["out"],"preserve":false}},
                  {{"name":"keep","paths":["base"],"preserve":true}}]
    }}"#,
            f.repo.display(),
            path.display()
        ),
    )
    .unwrap();
    fs::write(
        f.root.join("runner.sh"),
        r#"set -eu
input=$(cat)
case "$input" in *"suite.sh"*|*"diagnostic"*) exit 9 ;; esac
echo "$SWARM_WORK_PATHS" >> "$(dirname "$0")/calls"
echo correct > out"#,
    )
    .unwrap();
    assert!(ok(f.start("normal")).contains("verified"));
    ok(f.resume());
    assert_eq!(f.calls().trim(), r#"["out"]"#);
    assert_eq!(
        fs::read_to_string(f.root.join("suite-runs")).unwrap(),
        "run\nrun\n"
    );
    assert_eq!(
        fs::read_to_string(f.attempt("run/goal-suite.log")).unwrap(),
        "diagnostic\n"
    );
}

#[test]
fn suite_errors_cannot_trigger_work_or_verify_a_partial_report() {
    let f = Fixture::new();
    let path = f.root.join("suite.sh");
    let policy = format!(
        r#"{{
        "repository":"{}", "suite":"sh '{}'",
        "checks":[{{"name":"export","preserve":false}},{{"name":"keep","preserve":true}}]
    }}"#,
        f.repo.display(),
        path.display()
    );
    fs::write(f.root.join("policy.json"), policy).unwrap();
    fs::write(
        path,
        r#"echo '{"id":"export","outcome":"fail"}'
exit 1"#,
    )
    .unwrap();
    let o = f.start("normal");
    assert!(!o.status.success());
    assert!(
        output(&o).contains("missing result for \"keep\""),
        "{}",
        output(&o)
    );
    assert!(!f.root.join("calls").exists());
}

#[test]
fn source_suggestions_are_advisory_and_do_not_run_the_policy() {
    let f = Fixture::new();
    fs::write(f.repo.join("header.rs"), "pub fn emit_csv() {}\n").unwrap();
    fs::write(f.repo.join("app.rs"), "fn run() { emit_csv(); }\n").unwrap();
    std::os::unix::fs::symlink("header.rs", f.repo.join("linked.rs")).unwrap();
    f.git(&["add", "header.rs", "app.rs", "linked.rs"]);
    f.git(&["commit", "-m", "csv"]);
    fs::write(f.repo.join("local.rs"), "fn emit_csv() {}").unwrap();
    let preview = ok(f
        .cmd()
        .args(["goal", "fix emit_csv", ".", "--suggest-paths", "--json"])
        .output()
        .unwrap());
    assert!(
        preview.contains(r#""suggestions":["header.rs","app.rs"]"#),
        "{preview}"
    );
    assert!(preview.contains(r#""skipped":1"#));
    assert!(!preview.contains("local.rs"));

    let before = f.git(&["status", "--porcelain"]);
    let policy = f.root.join("policy.json");
    let raw = format!(
        r#"{{
        "repository":"{}", "suite":"touch '{}/ran'", "work_paths":["app.rs"],
        "checks":[{{"name":"example","example":"call emit_csv","preserve":false}},
                  {{"name":"unmatched","example":"unrelated_word","preserve":false}}]
    }}"#,
        f.repo.display(),
        f.root.display()
    );
    fs::write(&policy, &raw).unwrap();
    let mut cmd = f.cmd();
    cmd.args([
        "goal",
        "export",
        ".",
        "--suggest-paths",
        "--json",
        "--policy",
    ])
    .arg(&policy);
    let out = ok(cmd.output().unwrap());
    assert!(
        out.contains(r#""suggestions":["app.rs"]"#) && out.contains(r#""suggestions":[]"#),
        "{out}"
    );
    assert!(!out.contains("header.rs") && !out.contains("touch"));
    let rejected = cmd.args(["--execute", "--", "false"]).output().unwrap();
    assert!(!rejected.status.success());
    assert!(output(&rejected).contains("--suggest-paths"));
    assert_eq!(fs::read_to_string(policy).unwrap(), raw);
    assert!(!f.root.join("ran").exists());
    assert!(!f.root.join("home/goals").exists());
    assert_eq!(f.git(&["status", "--porcelain"]), before);
}

#[test]
fn incomplete_final_suite_cannot_verify_or_request_repairs() {
    let f = Fixture::new();
    let path = f.root.join("suite.sh");
    let policy = format!(
        r#"{{
        "repository":"{}", "suite":"sh '{}'", "work_paths":["out"],"repair_paths":["out"],
        "checks":[{{"name":"export","paths":["out"],"preserve":false}},
                  {{"name":"keep","preserve":true}}]
    }}"#,
        f.repo.display(),
        path.display()
    );
    fs::write(f.root.join("policy.json"), policy).unwrap();
    fs::write(
        f.root.join("runner.sh"),
        r#"set -eu
cat >/dev/null
echo called >> "$(dirname "$0")/calls"
echo correct > out"#,
    )
    .unwrap();
    fs::write(
        path,
        r#"if test -f out; then
    echo '{"id":"export","outcome":"pass"}'
    exit 0
fi
echo '{"id":"export","outcome":"fail"}'
echo '{"id":"keep","outcome":"pass"}'
exit 1"#,
    )
    .unwrap();
    let o = f.start("normal");
    assert!(!o.status.success());
    assert!(output(&o).contains("goal check error"), "{}", output(&o));
    assert!(!f.resume().status.success());
    assert_eq!(f.calls().trim(), "called");
    assert!(!f.attempt("repair.started").exists());
}

#[test]
fn component_salvage_lands_passing_components_and_drops_only_broken_component_without_repair() {
    let f = Fixture::new();
    let policy = format!(
        r#"{{
        "repository":"{}", "work_paths":["a.txt","b.txt"],
        "checks":[
            {{"name":"a","command":"test -f a.txt && grep -qx good a.txt","preserve":false,"paths":["a.txt"]}},
            {{"name":"b","command":"test -f b.txt && grep -qx good b.txt","preserve":false,"paths":["b.txt"]}}
        ]
    }}"#,
        f.repo.display()
    );
    fs::write(f.root.join("policy.json"), policy).unwrap();
    fs::write(
        f.root.join("runner.sh"),
        r#"set -eu
cat >/dev/null
echo good > a.txt
echo broken > b.txt"#,
    )
    .unwrap();
    let o = f
        .cmd()
        .args([
            "goal",
            "fix both",
            ".",
            "--execute",
            "--json",
            "--policy",
            f.root.join("policy.json").to_str().unwrap(),
            "--test",
            "! grep -qx broken b.txt 2>/dev/null || { echo GATE_ERR_B; exit 1; }",
            "--jobs",
            "1",
            "--",
            "sh",
            f.root.join("runner.sh").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(!o.status.success());
    let info = f.inspect();
    assert!(info.contains(r#""goal_verdict":"failed""#), "{info}");
    assert!(
        info.contains(r#""name":"a""#) && info.contains(r#""status":"passed""#),
        "{info}"
    );
    assert_eq!(f.review_file("a.txt"), "good");
    assert!(!f
        .git(&["ls-tree", "--name-only", &format!("swarm/{}", f.id())])
        .contains("b.txt"));
    let results = fs::read_to_string(f.attempt("run/results.tsv")).unwrap();
    assert!(results.contains("salvaged"), "{results}");
    assert!(results.contains("dropped: b.txt"), "{results}");
}

#[test]
fn component_salvage_and_parallel_mapped_repair_recover_with_suite_detail_and_gate_diagnostics() {
    let f = Fixture::new();
    let suite = f.root.join("suite.sh");
    let policy = format!(
        r#"{{
        "repository":"{}", "suite":"sh '{}'",
        "work_paths":["a.txt","b.txt","c.txt"],
        "repair_paths":["a.txt","b.txt","c.txt"],
        "checks":[
            {{"name":"a","paths":["a.txt"],"example":"a must be good","preserve":false}},
            {{"name":"b","paths":["b.txt"],"example":"b must be good","preserve":false}},
            {{"name":"c","paths":["c.txt"],"example":"c must be good with a long description so it gets its own bin while a and b share the other bin cleanly for salvage testing across independent files in one worker","preserve":false,"feedback":true}}
        ]
    }}"#,
        f.repo.display(),
        suite.display()
    );
    fs::write(f.root.join("policy.json"), policy).unwrap();
    fs::write(
        &suite,
        r#"rc=0
if grep -qx good a.txt 2>/dev/null; then
    echo '{"id":"a","outcome":"pass"}'
else
    echo '{"id":"a","outcome":"fail","detail":"HIDDEN_DETAIL_A"}'
    rc=1
fi
if grep -qx good b.txt 2>/dev/null; then
    echo '{"id":"b","outcome":"pass"}'
else
    echo '{"id":"b","outcome":"fail"}'
    rc=1
fi
if grep -qx good c.txt 2>/dev/null; then
    echo '{"id":"c","outcome":"pass"}'
else
    echo '{"id":"c","outcome":"fail","detail":"SUITE_DETAIL_C"}'
    rc=1
fi
exit $rc"#,
    )
    .unwrap();
    fs::write(
        f.root.join("runner.sh"),
        r#"set -eu
dir=$(dirname "$0")
input=$(cat)
case "$input" in
  *"Correct the failed requirements"*)
    case "$SWARM_WORK_PATHS" in
      '["b.txt"]')
        echo repair-b >> "$dir/calls"
        case "$input" in *GATE_ERR_B*) ;; *) exit 21 ;; esac
        case "$input" in *SUITE_DETAIL_C*|*HIDDEN_DETAIL_A*) exit 22 ;; esac
        echo good > b.txt ;;
      '["c.txt"]')
        echo repair-c >> "$dir/calls"
        case "$input" in *SUITE_DETAIL_C*) ;; *) exit 23 ;; esac
        case "$input" in *GATE_ERR_B*|*HIDDEN_DETAIL_A*) exit 24 ;; esac
        echo good > c.txt ;;
      *) exit 25 ;;
    esac ;;
  *)
    case "$SWARM_WORK_PATHS" in
      *a.txt*b.txt*|*b.txt*a.txt*)
        echo init-ab >> "$dir/calls"
        echo good > a.txt
        echo broken > b.txt ;;
      *c.txt*)
        echo init-c >> "$dir/calls"
        echo draft > c.txt ;;
      *) exit 26 ;;
    esac ;;
esac"#,
    )
    .unwrap();
    let out = ok(f
        .cmd()
        .args([
            "goal",
            "fix all three",
            ".",
            "--execute",
            "--json",
            "--policy",
            f.root.join("policy.json").to_str().unwrap(),
            "--test",
            "! grep -qx broken b.txt 2>/dev/null || { echo GATE_ERR_B; exit 1; }",
            "--jobs",
            "2",
            "--",
            "sh",
            f.root.join("runner.sh").to_str().unwrap(),
        ])
        .output()
        .unwrap());
    assert!(out.contains(r#""goal_verdict":"verified""#), "{out}");
    assert_eq!(f.review_file("a.txt"), "good");
    assert_eq!(f.review_file("b.txt"), "good");
    assert_eq!(f.review_file("c.txt"), "good");
    let calls = f.calls();
    assert!(calls.contains("repair-b"), "{calls}");
    assert!(calls.contains("repair-c"), "{calls}");
    assert_eq!(calls.lines().count(), 4, "{calls}");
}

#[test]
fn suite_detail_is_withheld_unless_check_enables_feedback() {
    let f = Fixture::new();
    let suite = f.root.join("suite.sh");
    let policy = format!(
        r#"{{
        "repository":"{}", "suite":"sh '{}'",
        "work_paths":["out.txt"],
        "repair_paths":["out.txt"],
        "checks":[
            {{"name":"out","paths":["out.txt"],"example":"out must be good","preserve":false}}
        ]
    }}"#,
        f.repo.display(),
        suite.display()
    );
    fs::write(f.root.join("policy.json"), policy).unwrap();
    fs::write(
        &suite,
        r#"if grep -qx good out.txt 2>/dev/null; then
    echo '{"id":"out","outcome":"pass"}'
    exit 0
fi
echo '{"id":"out","outcome":"fail","detail":"SECRET_DETAIL"}'
exit 1"#,
    )
    .unwrap();
    fs::write(
        f.root.join("runner.sh"),
        r#"set -eu
input=$(cat)
case "$input" in
  *"Correct the failed requirements"*)
    case "$input" in *SECRET_DETAIL*) exit 31 ;; esac
    echo good > out.txt ;;
  *)
    echo draft > out.txt ;;
esac"#,
    )
    .unwrap();
    let out = ok(f.start("normal"));
    assert!(out.contains(r#""goal_verdict":"verified""#), "{out}");
    assert_eq!(f.review_file("out.txt"), "good");
}

#[test]
fn retired_goal_modes_fail_before_dispatch_with_migration_guidance() {
    let f = Fixture::new();
    for field in [
        r#""collective":true"#,
        r#""experiment":{"validate":true,"command":"true","format":"case"}"#,
    ] {
        let policy = format!(
            r#"{{"repository":"{}","checks":[{{"name":"x","command":"true","preserve":false}}],{field}}}"#,
            f.repo.display()
        );
        fs::write(f.root.join("policy.json"), policy).unwrap();
        let result = f.start("normal");
        let message = output(&result);
        assert!(
            !result.status.success()
                && message.contains("0.3.0")
                && message.contains("mapped checks"),
            "{message}"
        );
        assert!(!f.root.join("calls").exists());
    }
}
