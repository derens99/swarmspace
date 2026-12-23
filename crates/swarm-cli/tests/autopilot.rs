#![cfg(unix)]
//! CLI, real Git and scripted local workers. No model or network service.
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static NONCE: AtomicU64 = AtomicU64::new(0);

use swarm_queue::json::{parse_json, JsonVal};

struct Lab(PathBuf);

fn output(out: Output, success: bool) -> String {
    let body = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.success(), success, "{body}");
    body
}

impl Lab {
    fn new(worker: &str, test: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "swarm-pilot-{}-{}-{}",
            NONCE.fetch_add(1, Ordering::Relaxed),
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("repo")).unwrap();
        let lab = Self(root.canonicalize().unwrap());
        lab.git(&["init", "-q", "-b", "main"]);
        lab.git(&["config", "user.name", "Test"]);
        lab.git(&["config", "user.email", "test@localhost"]);
        lab.git(&["config", "commit.gpgsign", "false"]);
        lab.git(&["config", "swarm.autoMergeMain", "true"]);
        lab.git(&["commit", "-qm", "base", "--allow-empty"]);
        let d = lab.0.display();
        fs::write(
            lab.0.join("worker"),
            format!("set -eu\ncat >/dev/null\necho run >> '{d}/count'\n{worker}\n"),
        )
        .unwrap();
        for (file, impact) in [("later", "friction"), ("report", "blocker")] {
            fs::write(lab.0.join(file),format!(r#"{{"goal":"run-clarity","id":"{file}","problem":"add {file}","evidence":"missing","improvement":"readable","paths":["{file}"],"check":"touch {d}/INJECTED","impact":"{impact}"}}"#)).unwrap();
        }
        fs::write(
            lab.0.join("policy"),
            format!(
                r#"{{
            "repository":"{d}/repo","goal":"run-clarity","test":"{test}",
            "runner":["/bin/sh","{d}/worker","{d}/repo","{d}"],
            "tasks":[
                {{"id":"later","observation":"later","paths":["later"],"check":"test -s later"}},
                {{"id":"report","observation":"report","paths":["report"],"check":"test -s report"}}
            ]
        }}"#
            ),
        )
        .unwrap();
        lab
    }

    fn git(&self, args: &[&str]) -> String {
        output(
            swarm_queue::process::git_command(&self.0.join("repo"))
                .args(args)
                .output()
                .unwrap(),
            true,
        )
        .trim()
        .to_string()
    }
    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
        cmd.current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .args(["autopilot", "repo"]);
        cmd
    }
    fn run(&self, flags: &[&str], success: bool) -> String {
        output(
            self.cmd()
                .args(["--policy", "policy"])
                .args(flags)
                .output()
                .unwrap(),
            success,
        )
    }
    fn count(&self) -> usize {
        fs::read_to_string(self.0.join("count"))
            .unwrap_or_default()
            .lines()
            .count()
    }
    fn state(&self) -> PathBuf {
        self.0.join("repo/.git/swarm-autopilot")
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const AUTO: &[&str] = &["--execute", "--auto-merge"];
const FIX: &str = "echo change >report";

#[test]
fn preview_scope_and_no_implicit_merge() {
    let lab = Lab::new(FIX, "true");
    let base = lab.git(&["rev-parse", "HEAD"]);
    let preview = lab.run(&[], true);
    assert!(
        preview.contains("Next · add report") && preview.contains("Alternative · add later"),
        "{preview}"
    );
    assert!(!lab.state().exists() && !lab.0.join("home").exists());
    for flags in [
        &["--auto-merge"][..],
        &["--execute", "--timeout", "0"],
        &["--execute", "--max-iterations", "101"],
        &["--execute", "--max-cost-usd", "0"],
        &["--execute", "--auto-merge", "--no-auto-merge"],
    ] {
        lab.run(flags, false);
    }
    assert_eq!(lab.count(), 0);
    let text = lab.run(&["--execute"], true);
    assert!(text.contains("branch ready"), "{text}");
    assert_eq!(lab.git(&["rev-parse", "HEAD"]), base);
    assert!(!lab.git(&["branch", "--list", "swarm/pilot-*"]).is_empty());
    assert!(!lab.0.join("INJECTED").exists());
    lab.run(AUTO, false);
    let pending =
        parse_json(&fs::read_to_string(lab.state().join("active.json")).unwrap()).unwrap();
    let id = pending.get("attempt").and_then(JsonVal::as_str).unwrap();
    output(
        lab.cmd().args(["--acknowledge", "wrong"]).output().unwrap(),
        false,
    );
    output(
        lab.cmd().args(["--acknowledge", id]).output().unwrap(),
        true,
    );
    assert_eq!(lab.count(), 1);
    assert!(!lab.state().join("active.json").exists());
}

#[test]
fn skip_quarantines_only_the_failure_and_stops_at_the_verified_branch() {
    // The higher-priority report task fails, then the later task succeeds.
    let lab = Lab::new(
        r#"if test "$(wc -l < "$2/count")" -eq 1; then exit 1; fi
echo done >later"#,
        "true",
    );
    let base = lab.git(&["rev-parse", "main"]);
    let output = lab.run(
        &[
            "--execute",
            "--no-auto-merge",
            "--on-failure",
            "skip",
            "--until-empty",
        ],
        true,
    );
    assert!(output.contains("branch ready for review"), "{output}");
    assert_eq!(lab.count(), 2);
    assert_eq!(lab.git(&["rev-parse", "main"]), base);
    let quarantine =
        parse_json(&fs::read_to_string(lab.state().join("quarantine.json")).unwrap()).unwrap();
    let items = quarantine.get("items").unwrap().as_arr().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].get("task_id").unwrap().as_str(), Some("report"));
    let active = parse_json(&fs::read_to_string(lab.state().join("active.json")).unwrap()).unwrap();
    assert_eq!(active.get("state").unwrap().as_str(), Some("review"));
    let branch = active.get("branch").unwrap().as_str().unwrap();
    assert_eq!(lab.git(&["show", &format!("{branch}:later")]), "done");
}

#[test]
fn approved_scopes_and_two_verified_iterations() {
    let lab = Lab::new(
        "if test -e report; then echo second >later; else echo first >report; fi",
        "true",
    );
    let text = lab.run(
        &["--execute", "--auto-merge", "--max-iterations", "2"],
        true,
    );
    assert_eq!(text.matches("Merged into local main").count(), 2, "{text}");
    assert_eq!(lab.git(&["rev-list", "--count", "HEAD"]), "3");
    assert_eq!(lab.git(&["show", "HEAD:report"]), "first");
    assert_eq!(lab.git(&["show", "HEAD:later"]), "second");
    assert_eq!(lab.git(&["status", "--porcelain"]), "");
    assert!(lab.git(&["branch", "--list", "swarm/pilot-*"]).is_empty());
    assert!(lab.run(AUTO, true).contains("already on local main"));
    assert_eq!(lab.count(), 2);
    let next = output(
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .current_dir(&lab.0)
            .env("SWARM_HOME", lab.0.join("home"))
            .args([
                "next",
                "repo",
                "--observation",
                "report",
                "--observation",
                "later",
            ])
            .output()
            .unwrap(),
        true,
    );
    assert!(next.contains("already on local main"), "{next}");
}

#[test]
fn crash_after_merge_reconciles_without_launching_another_task() {
    let lab = Lab::new(FIX, "true");
    lab.run(AUTO, true);
    let saved = fs::read_dir(lab.state())
        .unwrap()
        .flatten()
        .find(|f| f.file_name().to_string_lossy().starts_with("done-"))
        .unwrap();
    // A crash while auto_merge_branch returned but before the last checkpoint.
    let mut record = parse_json(&fs::read_to_string(saved.path()).unwrap()).unwrap();
    let JsonVal::Obj(map) = &mut record else {
        unreachable!()
    };
    map.insert("state".into(), JsonVal::Str("verified".into()));
    map.remove("merged_tip");
    fs::write(lab.state().join("active.json"), record.to_json_string()).unwrap();
    fs::remove_file(saved.path()).unwrap();
    assert!(lab.run(AUTO, true).contains("Confirmed prior merge"));
    assert!(saved.path().exists());
    assert_eq!(lab.count(), 1);
    assert_eq!(lab.git(&["rev-list", "--count", "HEAD"]), "2");
}

#[test]
fn failed_checks_no_improvement_or_out_of_scope_stop_once() {
    for (worker, project) in [
        ("exit 1", "true"),
        ("true", "true"),
        ("touch report", "true"),
        ("echo yes >report; echo extra >other", "true"),
        ("ln -s .git/HEAD report", "true"),
        (FIX, "test ! -s report"),
        // Passes in the run's gate, fails in the final check before the merge.
        (
            FIX,
            "test ! -s report || test ${PWD##*/} != final-check-worktree",
        ),
    ] {
        let lab = Lab::new(worker, project);
        let base = lab.git(&["rev-parse", "HEAD"]);
        let text = lab.run(AUTO, false);
        assert!(text.contains("Stopped for review"), "{text}");
        assert_eq!(lab.git(&["rev-parse", "HEAD"]), base, "{text}");
        assert!(lab.run(AUTO, false).contains("No retry"));
        assert_eq!(lab.count(), 1);
    }
}

#[test]
fn guard_against_dirty_stale_or_changed_authority() {
    let lab = Lab::new(FIX, "true");
    fs::write(lab.0.join("repo/dirty"), "keep me").unwrap();
    lab.run(AUTO, false);
    assert_eq!(
        fs::read_to_string(lab.0.join("repo/dirty")).unwrap(),
        "keep me"
    );
    fs::remove_file(lab.0.join("repo/dirty")).unwrap();
    lab.git(&["switch", "-qc", "different"]);
    lab.run(AUTO, false);
    lab.git(&["switch", "-q", "main"]);
    let file = lab.0.join("report");
    fs::write(
        &file,
        fs::read_to_string(&file)
            .unwrap()
            .replace("[\"report\"]", "[\"other\"]"),
    )
    .unwrap();
    lab.run(AUTO, false);
    assert_eq!(lab.count(), 0);
    let lab = Lab::new(FIX, "true");
    let path = lab.0.join("policy");
    let original = fs::read_to_string(&path).unwrap();
    let new_test = format!(
        "git -C '{}' commit --allow-empty -qm other",
        lab.0.join("repo").display()
    );
    fs::write(
        &path,
        original.replace("\"test\":\"true\"", &format!("\"test\":\"{new_test}\"")),
    )
    .unwrap();
    lab.run(AUTO, false);
    assert_eq!(lab.count(), 0);
    let lab = Lab::new("echo fixed >report; echo ' ' >> \"$2/policy\"", "true");
    lab.run(AUTO, false);
    assert_eq!(lab.git(&["rev-list", "--count", "HEAD"]), "1");
}

#[test]
fn rechecks_the_combined_tree_on_main_movement() {
    for (test, pass) in [
        ("true", true),
        ("test ! -e concurrent || test ! -e report", false),
    ] {
        let lab = Lab::new(
            r#"echo change >report
touch "$2/ready"
i=0
while [ ! -f "$2/moved" ] && [ "$i" -lt 200 ]; do
    sleep 0.05
    i=$((i + 1))
done"#,
            test,
        );
        let repo_dir = lab.0.join("repo");
        let ready = lab.0.join("ready");
        let moved = lab.0.join("moved");
        let mover = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
            while !ready.exists() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if ready.exists() {
                fs::write(repo_dir.join("concurrent"), "independent\n").unwrap();
                let _ = swarm_queue::process::git_command(&repo_dir)
                    .args(["add", "concurrent"])
                    .output()
                    .unwrap();
                let _ = swarm_queue::process::git_command(&repo_dir)
                    .args([
                        "-c",
                        "user.name=Test",
                        "-c",
                        "user.email=test@localhost",
                        "commit",
                        "-qm",
                        "independent",
                    ])
                    .output()
                    .unwrap();
                fs::write(&moved, "1\n").unwrap();
            }
        });
        lab.run(AUTO, pass);
        mover.join().unwrap();
        assert_eq!(lab.git(&["show", "main:concurrent"]), "independent");
        assert_eq!(lab.0.join("repo/report").exists(), pass);
        assert_eq!(lab.count(), 1);
    }
}

#[test]
fn deadline_and_checkout_lease_stop_concurrent_or_duplicate_work() {
    let lab = Lab::new("sleep 30; echo late >report", "true");
    let first = lab
        .cmd()
        .args([
            "--policy",
            "policy",
            "--execute",
            "--auto-merge",
            "--timeout",
            "5",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    for _ in 0..150 {
        if lab.count() == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert_eq!(lab.count(), 1);
    assert!(lab.run(AUTO, false).contains("another autopilot"));
    output(first.wait_with_output().unwrap(), false);
    assert!(!lab.0.join("repo/report").exists());
    assert_eq!(lab.count(), 1);
}

#[test]
fn green_baseline_and_invalid_policy_never_dispatch() {
    let lab = Lab::new(FIX, "true");
    fs::write(lab.0.join("repo/report"), "already here").unwrap();
    lab.git(&["add", "report"]);
    lab.git(&["commit", "-qm", "existing"]);
    assert!(lab.run(AUTO, true).contains("already passes"));
    assert!(!lab.state().join("active.json").exists());
    let path = lab.0.join("policy");
    let policy = fs::read_to_string(&path).unwrap();
    fs::write(&path, policy.replace("run-clarity", "other")).unwrap();
    lab.run(AUTO, false);
    fs::write(
        &path,
        policy.replace("\"tasks\"", "\"max_cost_usd\":1,\"tasks\""),
    )
    .unwrap();
    lab.run(AUTO, false);
    assert_eq!(lab.count(), 0);
}

#[test]
fn the_goal_baseline_check_runs_through_the_gate_wrapper() {
    let lab = Lab::new(FIX, "true");
    let d = lab.0.display();
    fs::write(
        lab.0.join("wrapper.sh"),
        format!("#!/bin/sh\n{{ printf '[%s]' \"$@\"; echo; }} >> '{d}/wrapped.log'\nexec \"$@\"\n"),
    )
    .unwrap();
    fs::write(
        lab.0.join("repo/swarm.toml"),
        format!("[gate]\nwrapper = \"sh '{d}/wrapper.sh'\"\n[slots]\ndisk_floor_gb = 0\n"),
    )
    .unwrap();
    fs::write(lab.0.join("repo/report"), "already here").unwrap();
    lab.git(&["add", "report", "swarm.toml"]);
    lab.git(&["commit", "-qm", "existing"]);
    assert!(lab.run(AUTO, true).contains("already passes"));
    assert_eq!(lab.count(), 0);
    let recorded = fs::read_to_string(lab.0.join("wrapped.log")).unwrap_or_default();
    assert!(recorded.contains("[sh][-c][test -s report]"), "{recorded}");
}

#[test]
fn worker_preflight_stays_in_the_sandbox_and_the_queue_checks_again() {
    let lab = Lab::new(
        r#"echo ready >report
test ! -e ../accept.sh
sh .swarm/accept
test -s .swarm/accept.log
test ! -e ../accept.out
test -d .swarm/tmp
"#,
        "true",
    );
    let policy = lab.0.join("policy");
    let check = r#"if test "$SWARM_ACCEPT_PREFLIGHT" = 1; then
        test "$TMPDIR" = "$PWD/.swarm/tmp" || exit 2; fi; test -s report"#;
    let text = fs::read_to_string(&policy).unwrap().replace(
        r#""test -s report""#,
        &JsonVal::Str(check.replace('\n', " ")).to_json_string(),
    );
    fs::write(policy, text).unwrap();
    lab.run(AUTO, true);
    let saved = fs::read_dir(lab.state())
        .unwrap()
        .flatten()
        .find(|f| f.file_name().to_string_lossy().starts_with("done-"))
        .unwrap();
    let record = parse_json(&fs::read_to_string(saved.path()).unwrap()).unwrap();
    let run = PathBuf::from(record.get("run").unwrap().as_str().unwrap());
    let summary = parse_json(&fs::read_to_string(run.join("summary.json")).unwrap()).unwrap();
    for key in ["accept_preflight_runs", "accept_runs"] {
        assert_eq!(summary.get(key).and_then(JsonVal::as_u64), Some(1));
    }
    assert_eq!(lab.git(&["ls-files"]), "report");
}

impl Lab {
    fn default_policy(&self) -> PathBuf {
        let id = swarm_queue::config::repo_id_for(&self.0.join("repo"));
        let home = self.0.join("home/autopilot").join(id);
        fs::create_dir_all(&home).unwrap();
        home.join("policy.json")
    }

    fn rpc(&self, name: &str, args: &str, ok: bool) -> JsonVal {
        use std::io::Write;
        use std::process::Stdio;
        let mut server = Command::new(env!("CARGO_BIN_EXE_swarm"))
            .env("SWARM_HOME", self.0.join("home"))
            .args(["mcp", "--data-dir"])
            .arg(self.0.join("mcp"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(server.stdin.take().unwrap(),r#"{{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#).unwrap();
        let out = output(server.wait_with_output().unwrap(), true);
        let parsed = parse_json(out.trim()).unwrap();
        let res = parsed.get("result").unwrap();
        assert_eq!(
            res.get("isError")
                .and_then(JsonVal::as_bool)
                .unwrap_or(false),
            !ok,
            "{out}"
        );
        res.get("structuredContent")
            .cloned()
            .unwrap_or(JsonVal::Null)
    }
}

#[test]
fn discovered_work_uses_saved_worker_and_reports_final_git_state() {
    let lab = Lab::new("exit 3", "true");
    let d = lab.0.display();
    fs::write(
        lab.0.join("repo/title"),
        "TODO(swarm): show the verified destination\n",
    )
    .unwrap();
    lab.git(&["add", "title"]);
    lab.git(&["commit", "-qm", "issue"]);
    let policy = lab.default_policy();
    fs::write(
        &policy,
        format!(
            r#"{{
      "repository":"{d}/repo","goal":"run-clarity","runner":["/bin/sh","-c","exit 3"],
      "workers":[{{"name":"Docs","runner":["/bin/sh","{d}/doc-worker"]}}],
      "tasks":[],"test":"true","recent_runs":2,
      "discovery":[{{"kind":"todo","path":"title","check":"grep -q complete title"}}]
    }}"#
        ),
    )
    .unwrap();
    fs::write(
        lab.0.join("doc-worker"),
        "cat >/dev/null; echo complete >title",
    )
    .unwrap();
    let before = output(lab.cmd().output().unwrap(), true);
    assert!(before.contains("show the verified destination"), "{before}");
    assert!(!lab.state().exists());
    let old = lab.0.join("prior");
    fs::create_dir(&old).unwrap();
    swarm_queue::lifecycle::save_run_manifest(
        &old,
        &swarm_queue::lifecycle::RunManifest {
            repo: lab.0.join("repo"),
            branch: "previous".into(),
            test: "true".into(),
            runner: vec!["/bin/false".into()],
            base: lab.git(&["rev-parse", "HEAD"]),
            tasks: vec![],
        },
    )
    .unwrap();
    // The MCP server only acts on run directories in its own registry.
    fs::create_dir_all(lab.0.join("mcp")).unwrap();
    fs::write(
        lab.0.join("mcp/runs.tsv"),
        format!("prior\tprevious\t{d}/repo\t{d}/prior\t0\t1\n"),
    )
    .unwrap();
    let query = format!(r#"{{"run_dir":"{d}/prior"}}"#);
    let snapshot = lab.rpc("app_poll_run", &query, true);
    let settings = snapshot
        .get("state")
        .unwrap()
        .get("dashboard")
        .unwrap()
        .get("autopilot")
        .unwrap();
    let version = settings.get("version").unwrap().as_str().unwrap();
    assert!(!settings.to_json_string().contains("doc-worker"));
    let set = |name: &str, hash: &str, ok| {
        lab.rpc(
            "app_set_worker",
            &format!(r#"{{"run_dir":"{d}/prior","worker":"{name}","version":"{hash}"}}"#),
            ok,
        )
    };
    set("/bin/sh", version, false);
    set("Docs", "old-policy", false);
    set("Docs", version, true);
    let result = output(lab.cmd().args(AUTO).output().unwrap(), true);
    assert!(result.contains("Merged into local main"), "{result}");
    let run = result.lines().nth(1).unwrap();
    let state = lab.rpc("swarm_status", &format!(r#"{{"run_dir":"{run}"}}"#), true);
    let dashboard = state.get("state").unwrap().get("dashboard").unwrap();
    assert_eq!(dashboard.get("worker").unwrap().as_str(), Some("Docs"));
    assert_eq!(dashboard.get("can_merge").unwrap().as_bool(), Some(false));
    assert_eq!(dashboard.get("on_target").unwrap().as_bool(), Some(true));
    assert_eq!(state.get("running").unwrap().as_bool(), Some(false));
    assert!(lab
        .rpc("swarm_list_runs", "{}", true)
        .to_json_string()
        .contains(run));
    let record = fs::read_to_string(PathBuf::from(run).join("run-manifest.tsv")).unwrap();
    lab.rpc(
        "app_merge_run",
        &format!(r#"{{"run_dir":"{run}","repo":"{d}/repo","branch":"old"}}"#),
        false,
    );
    assert_eq!(
        fs::read_to_string(PathBuf::from(run).join("run-manifest.tsv")).unwrap(),
        record
    );
    let after = output(lab.cmd().output().unwrap(), true);
    assert!(!after.contains("Next ·"), "{after}");
    assert_eq!(lab.git(&["show", "HEAD:title"]), "complete");
}

#[test]
fn cli_autopilot_is_live_across_worker_and_final_checks() {
    use std::{thread, time::Duration};
    let lab = Lab::new(
        "echo ok >report; while ! test -f \"$2/go\"; do sleep .05; done",
        "true",
    );
    let d = lab.0.display();
    let policy = lab.0.join("policy");
    let raw=fs::read_to_string(&policy).unwrap().replace("test -s report",&format!("test -s report || exit 1; if test -f '{d}/accepted'; then touch '{d}/final'; while ! test -f '{d}/done'; do sleep .05; done; else touch '{d}/accepted'; fi"));
    fs::write(&policy, raw).unwrap();
    let mut cmd = lab.cmd();
    cmd.args(["--policy", "policy", "--timeout", "40"])
        .args(AUTO);
    let child = thread::spawn(move || cmd.output().unwrap());
    let wait = |path: &str| {
        for _ in 0..350 {
            if lab.0.join(path).exists() {
                return;
            }
            thread::sleep(Duration::from_millis(50));
        }
        panic!("did not reach {path}");
    };
    wait("count");
    let marker = parse_json(&fs::read_to_string(lab.state().join("active.json")).unwrap()).unwrap();
    let run = marker.get("run").unwrap().as_str().unwrap();
    let query = format!(r#"{{"run_dir":"{run}"}}"#);
    let active = lab.rpc("swarm_status", &query, true);
    fs::write(lab.0.join("go"), "").unwrap();
    wait("final");
    let checking = lab.rpc("app_poll_run", &query, true);
    fs::write(lab.0.join("done"), "").unwrap();
    output(child.join().unwrap(), true);
    for reply in [&active, &checking] {
        assert_eq!(reply.get("running").unwrap().as_bool(), Some(true));
        let row = reply
            .get("runs")
            .unwrap()
            .as_arr()
            .unwrap()
            .iter()
            .find(|r| r.get("run_dir").unwrap().as_str() == Some(run))
            .unwrap();
        assert_eq!(row.get("running").unwrap().as_bool(), Some(true));
        assert_eq!(row.get("finished").unwrap().as_bool(), Some(false));
    }
    assert!(checking.to_json_string().contains("Final checks"));
    assert_eq!(
        lab.rpc("swarm_status", &query, true)
            .get("running")
            .unwrap()
            .as_bool(),
        Some(false)
    );
}

#[test]
fn documentation_discovery_uses_the_tool_inventory_and_honors_feedback() {
    let lab = Lab::new("exit 3", "true");
    fs::write(lab.0.join("repo/guide.md"), "Try swarm_start.").unwrap();
    lab.git(&["add", "guide.md"]);
    lab.git(&["commit", "-qm", "incomplete guide"]);
    let path = lab.default_policy();
    fs::write(path,format!(r#"{{"repository":"{}/repo","goal":"run-clarity","runner":["/bin/sh"],"tasks":[],"test":"true","discovery":[{{"kind":"mcp-docs","path":"guide.md","check":"exit 1"}}]}}"#,lab.0.display())).unwrap();
    let call = |flags: &[&str]| {
        output(
            Command::new(env!("CARGO_BIN_EXE_swarm"))
                .current_dir(&lab.0)
                .env("SWARM_HOME", lab.0.join("home"))
                .args(flags)
                .output()
                .unwrap(),
            true,
        )
    };
    let raw = call(&["next", "repo", "--autopilot", "--json"]);
    let review = parse_json(raw.trim()).unwrap();
    let next = review.get("recommendation").unwrap();
    let evidence = next.get("evidence").unwrap().to_json_string();
    assert!(
        evidence.contains("swarm_status")
            && !evidence.contains("swarm_start")
            && !evidence.contains("app_set_worker")
    );
    let id = next.get("id").unwrap().as_str().unwrap();
    call(&[
        "feedback",
        "repo",
        "--autopilot",
        "--reject",
        id,
        "--reason",
        "Out of scope",
    ]);
    let held = output(lab.cmd().args(AUTO).output().unwrap(), true);
    assert!(held.contains("No new work"), "{held}");
    assert_eq!(lab.count(), 0);
}

#[test]
fn a_weak_goal_check_cannot_mask_an_unresolved_marker() {
    let lab = Lab::new("echo complete >>title", "true");
    fs::write(lab.0.join("repo/title"), "TODO(swarm): missing title\n").unwrap();
    lab.git(&["add", "title"]);
    lab.git(&["commit", "-qm", "before"]);
    let d = lab.0.display();
    fs::write(lab.default_policy(),format!(r#"{{"repository":"{d}/repo","goal":"run-clarity","runner":["/bin/sh","{d}/worker"],"tasks":[],"test":"true","discovery":[{{"kind":"todo","path":"title","check":"grep -q complete title"}}]}}"#)).unwrap();
    let base = lab.git(&["rev-parse", "HEAD"]);
    output(lab.cmd().args(AUTO).output().unwrap(), false);
    assert_eq!(lab.count(), 1);
    assert_eq!(base, lab.git(&["rev-parse", "HEAD"]));
}

fn discovery_policy(lab: &Lab, rules: &str) {
    let d = lab.0.display();
    fs::write(
        lab.0.join("policy"),
        format!(
            r#"{{
            "repository":"{d}/repo","goal":"run-clarity","runner":["/bin/sh","{d}/worker"],
            "tasks":[],"test":"true","discovery":[{rules}]
        }}"#
        ),
    )
    .unwrap();
}

#[test]
fn tool_names_alone_do_not_clear_false_availability_claims() {
    let lab = Lab::new("echo covered >>guide.md", "true");
    let guide = include_str!("../../../plugins/codex/README.md");
    fs::write(
        lab.0.join("repo/guide.md"),
        format!("{guide}\nThere is no `swarm_goal` tool.\n"),
    )
    .unwrap();
    lab.git(&["add", "guide.md"]);
    lab.git(&["commit", "-qm", "contradictory guide"]);
    discovery_policy(
        &lab,
        r#"{"kind":"mcp-docs","path":"guide.md","check":"grep -q '^covered$' guide.md"}"#,
    );
    let start = lab.git(&["rev-parse", "HEAD"]);
    let review = lab.run(&[], true);
    assert!(review.contains("unavailable: swarm_goal"), "{review}");
    assert_eq!(lab.count(), 0);
    lab.run(AUTO, false);
    assert_eq!(lab.count(), 1);
    assert_eq!(lab.git(&["rev-parse", "HEAD"]), start);
}

const OLD_TESTS: &str = "#[test]\nfn original() { assert!(true); }\n";
const NEW_TESTS: &str = "#[test]\nfn newer() { assert!(true); }\n";

fn test_history(lab: &Lab, current: &str) -> String {
    let path = lab.0.join("repo/checks.rs");
    fs::write(&path, OLD_TESTS).unwrap();
    lab.git(&["add", "checks.rs"]);
    lab.git(&["commit", "-qm", "original test"]);
    let baseline = lab.git(&["rev-parse", "HEAD"]);
    fs::write(path, current).unwrap();
    lab.git(&["commit", "-qam", "change tests"]);
    discovery_policy(
        lab,
        &format!(
            r#"{{"kind":"test-regressions","path":"checks.rs","baseline":"{baseline}","check":"grep -q 'fn original' checks.rs"}}"#
        ),
    );
    baseline
}

#[test]
fn test_regression_repair_keeps_newer_tests_and_clears_the_finding() {
    let lab = Lab::new(&format!("printf '%s' '{OLD_TESTS}' >>checks.rs"), "true");
    let baseline = test_history(&lab, NEW_TESTS);
    // Uncommitted edits never supply discovery evidence.
    let path = lab.0.join("repo/checks.rs");
    fs::write(&path, OLD_TESTS).unwrap();
    let preview = lab.run(&[], true);
    assert!(
        preview.contains(&baseline) && preview.contains("deleted test function 'original'"),
        "{preview}"
    );
    assert_eq!(lab.count(), 0);
    fs::write(path, NEW_TESTS).unwrap();
    let result = lab.run(AUTO, true);
    assert!(result.contains("Merged into local main"), "{result}");
    assert_eq!(
        lab.git(&["show", "HEAD:checks.rs"]),
        format!("{NEW_TESTS}{OLD_TESTS}").trim_end()
    );
    assert!(!lab.run(&[], true).contains("Restore test coverage"));
    assert_eq!(lab.count(), 1);
}

#[test]
fn a_repair_cannot_remove_newer_tests_or_fake_the_original() {
    for worker in [
        format!("printf '%s' '{OLD_TESTS}' >checks.rs"),
        "echo '#[test]' >>checks.rs\necho 'fn original() {}' >>checks.rs".into(),
    ] {
        let lab = Lab::new(&worker, "true");
        test_history(&lab, NEW_TESTS);
        let start = lab.git(&["rev-parse", "HEAD"]);
        lab.run(AUTO, false);
        assert_eq!(lab.count(), 1);
        assert_eq!(lab.git(&["rev-parse", "HEAD"]), start);
    }
}

#[test]
fn discovery_rejects_moving_or_unrelated_baselines_and_reports_weakening() {
    let lab = Lab::new("exit 3", "true");
    let start = test_history(&lab, "#[test]\n#[ignore]\nfn original() { return; }\n");
    let review = lab.run(&[], true);
    for reason in [
        "skip/ignore",
        "early return/pass",
        "reduced assertion count",
    ] {
        assert!(review.contains(reason), "{review}");
    }
    let unrelated = lab.git(&["commit-tree", "HEAD^{tree}", "-m", "separate root"]);
    for baseline in ["main", &start[..10], &unrelated] {
        discovery_policy(
            &lab,
            &format!(
                r#"{{"kind":"test-regressions","path":"checks.rs","baseline":"{baseline}","check":"exit 1"}}"#
            ),
        );
        let msg = lab.run(&[], false);
        assert!(msg.contains("baseline"), "{msg}");
    }
    assert_eq!(lab.count(), 0);
}

#[test]
fn unattended_until_empty_backlog_drain_quarantines_unsolvable_and_caps_cost() {
    // 1) Drain 3 backlog items where task 02 fails permanently and is quarantined
    // via `--on-failure skip`, while tasks 01 and 03 merge to `main`.
    let lab = Lab::new("true", "true");
    let d = lab.0.display();
    let script = format!(
        r#"set -eu
prompt=$(cat)
echo run >> '{d}/count'
if printf '%s' "$prompt" | grep -q 'FAIL_ME'; then
    echo 'still failing' >&2
    exit 1
elif printf '%s' "$prompt" | grep -q 'TASK_ONE'; then
    echo 'one' >> deliverables.txt
elif printf '%s' "$prompt" | grep -q 'TASK_THREE'; then
    echo 'three' >> deliverables.txt
fi
echo '{{"type":"result","total_cost_usd":0.06}}'
"#
    );
    fs::write(lab.0.join("backlog-worker"), &script).unwrap();
    fs::create_dir_all(lab.0.join("repo/backlog")).unwrap();
    fs::write(
        lab.0.join("repo/backlog/01-first.md"),
        "---\r\nname: step\tone\r\n---\r\nAdd\tone to deliverables.txt.\r\n\r\n  Use TASK_ONE ✓\r\n",
    )
    .unwrap();
    fs::write(
        lab.0.join("repo/backlog/02-unsolvable.md"),
        "---\nname: two\n---\nFAIL_ME: intentional failure\n",
    )
    .unwrap();
    fs::write(
        lab.0.join("repo/backlog/03-third.md"),
        "---\nname: three\n---\nTASK_THREE: add three to deliverables.txt\n",
    )
    .unwrap();
    lab.git(&["add", "backlog"]);
    lab.git(&["commit", "-qm", "seed backlog"]);

    fs::write(
        lab.0.join("policy"),
        format!(
            r#"{{
                "repository":"{d}/repo","goal":"run-clarity","test":"true",
                "runner":["/bin/sh","{d}/backlog-worker"],
                "tasks":[],
                "discovery":[{{
                    "kind":"backlog_dir",
                    "path":"backlog",
                    "paths":["deliverables.txt"],
                    "check":"test -s deliverables.txt"
                }}]
            }}"#
        ),
    )
    .unwrap();

    let preview = lab.run(&[], true);
    assert!(preview.contains("Backlog task: step one"), "{preview}");
    assert!(
        preview.contains("Evidence · backlog/01-first.md · Add one to deliverables.txt."),
        "{preview}"
    );
    assert!(
        preview.contains("Gain · Add one to deliverables.txt. Use TASK_ONE ✓"),
        "{preview}"
    );
    let out = lab.run(
        &[
            "--execute",
            "--auto-merge",
            "--until-empty",
            "--on-failure",
            "skip",
        ],
        true,
    );
    assert!(
        out.contains("2 merged") && out.contains("1 quarantined"),
        "{out}"
    );
    let content = lab.git(&["show", "main:deliverables.txt"]);
    assert!(content.contains("one"), "{content}");
    assert!(content.contains("three"), "{content}");
    assert_eq!(lab.count(), 3);
    let q_file = lab.0.join("repo/.git/swarm-autopilot/quarantine.json");
    assert!(q_file.is_file(), "quarantine.json should exist");

    // 2) Cumulative `--max-cost-usd` stops before a 2nd backlog batch once $0.06 >= $0.05.
    let lab2 = Lab::new("true", "true");
    let d2 = lab2.0.display();
    let script2 = format!(
        r#"set -eu
prompt=$(cat)
echo run >> '{d2}/count'
if printf '%s' "$prompt" | grep -q 'TASK_ONE'; then
    echo 'one' >> deliverables.txt
elif printf '%s' "$prompt" | grep -q 'TASK_THREE'; then
    echo 'three' >> deliverables.txt
fi
echo '{{"type":"result","total_cost_usd":0.06}}'
"#
    );
    fs::write(lab2.0.join("backlog-worker"), &script2).unwrap();
    fs::create_dir_all(lab2.0.join("repo/backlog")).unwrap();
    fs::write(
        lab2.0.join("repo/backlog/01-first.md"),
        "---\nname: one\n---\nTASK_ONE\n",
    )
    .unwrap();
    fs::write(
        lab2.0.join("repo/backlog/02-third.md"),
        "---\nname: three\n---\nTASK_THREE\n",
    )
    .unwrap();
    lab2.git(&["add", "backlog"]);
    lab2.git(&["commit", "-qm", "seed two tasks"]);
    fs::write(
        lab2.0.join("policy"),
        format!(
            r#"{{
                "repository":"{d2}/repo","goal":"run-clarity","test":"true",
                "runner":["/bin/sh","{d2}/backlog-worker"],
                "tasks":[],
                "discovery":[{{
                    "kind":"backlog_dir",
                    "path":"backlog",
                    "paths":["deliverables.txt"],
                    "check":"test -s deliverables.txt"
                }}]
            }}"#
        ),
    )
    .unwrap();
    let msg = lab2.run(
        &[
            "--execute",
            "--auto-merge",
            "--until-empty",
            "--max-cost-usd",
            "0.05",
        ],
        false,
    );
    assert!(msg.contains("cost") || msg.contains("budget"), "{msg}");
}

// Use an inline runner here so the tests also cover a private Linux /tmp.
fn unattended_fixture(gate: &str) -> Lab {
    let lab = Lab::new("", gate);
    let path = lab.0.join("policy");
    let mut policy = parse_json(&fs::read_to_string(&path).unwrap()).unwrap();
    let JsonVal::Obj(ref mut values) = policy else {
        panic!("invalid fixture")
    };
    values.insert("runner".into(), JsonVal::Arr([
        "/bin/sh", "-c",
        "cat >/dev/null; echo dispatched; if test -f report; then echo second >later; else echo first >report; fi"
    ].into_iter().map(swarm_queue::json::string).collect()));
    fs::write(path, policy.to_json_string()).unwrap();
    lab
}

fn dispatches(lab: &Lab) -> usize {
    let runs = lab.default_policy().with_file_name("runs");
    fs::read_dir(runs)
        .unwrap()
        .map(|entry| {
            let log = entry.unwrap().path().join("run/agent-1/agent.log");
            if !log.try_exists().unwrap() {
                return 0;
            }
            swarm_queue::worker_git::read_control_file(&log)
                .unwrap()
                .lines()
                .filter(|line| *line == "dispatched")
                .count()
        })
        .sum()
}

#[test]
fn until_empty_honors_an_explicit_one_task_limit() {
    for limits in [
        ["--until-empty", "--max-iterations=1"],
        ["--max-iterations=1", "--until-empty"],
    ] {
        let lab = unattended_fixture("true");
        lab.run(&["--execute", "--auto-merge", limits[0], limits[1]], true);
        assert_eq!(dispatches(&lab), 1, "{limits:?}");
        assert_eq!(lab.git(&["show", "HEAD:report"]), "first");
        assert!(!lab.0.join("repo/later").exists());
    }
}

#[test]
fn a_broken_goal_probe_requires_review_even_in_skip_mode() {
    let lab = unattended_fixture("true");
    let policy = lab.0.join("policy");
    let changed = fs::read_to_string(&policy)
        .unwrap()
        .replace("test -s report", "exit 2");
    fs::write(policy, changed).unwrap();
    let base = lab.git(&["rev-parse", "HEAD"]);
    let output = lab.run(
        &[
            "--execute",
            "--auto-merge",
            "--until-empty",
            "--on-failure",
            "skip",
        ],
        false,
    );
    assert!(output.contains("baseline"), "{output}");
    assert_eq!(dispatches(&lab), 0);
    assert_eq!(lab.git(&["rev-parse", "HEAD"]), base);
    assert!(!lab.state().join("quarantine.json").exists());
    assert!(lab.state().join("active.json").is_file());
}

#[test]
fn a_red_project_baseline_never_quarantines_unattempted_work() {
    let lab = unattended_fixture("exit 7");
    let base = lab.git(&["rev-parse", "HEAD"]);
    let text = lab.run(
        &[
            "--execute",
            "--no-auto-merge",
            "--until-empty",
            "--on-failure",
            "skip",
        ],
        false,
    );
    assert!(text.contains("baseline"), "{text}");
    assert_eq!(dispatches(&lab), 0);
    assert_eq!(lab.git(&["rev-parse", "HEAD"]), base);
    assert!(!lab.state().join("quarantine.json").exists());
    assert!(lab.state().join("active.json").is_file());
}
