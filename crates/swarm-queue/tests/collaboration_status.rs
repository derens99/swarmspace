use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::thread;
use std::time::{Duration, Instant};

use swarm_queue::assist::Collaboration;
use swarm_queue::communication::{
    AgreementRegistry, AttemptId, CommunicationJournal, EventPayload, RequestKey, StableTaskId,
};
use swarm_queue::inspection::inspect;
use swarm_queue::json::{parse_json, JsonVal as J};
use swarm_queue::lifecycle::{
    load_resume_tasks, load_run_manifest, save_manifest_extra, save_run_manifest, RunManifest,
};
use swarm_queue::mcp::{handle_rpc_request, McpConfig};
use swarm_queue::process::git_command;
use swarm_queue::viz::write_viz_html;
use swarm_queue::{
    resume_with_context, run_with_context, Run, RunContext, RunOptions, SandboxMode,
};

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn isolated(test: &str, work: impl FnOnce(&Path)) {
    if let Some(root) = std::env::var_os("SWARM_STATUS_TEST_ROOT") {
        work(Path::new(&root));
        return;
    }
    let root = std::env::temp_dir().join(format!("swarm-status-{}-{test}", process::id()));
    fs::create_dir(&root).unwrap();
    let root = Scratch(root.canonicalize().unwrap());
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("collaboration_status::{test}"),
            "--nocapture",
        ])
        .env("SWARM_HOME", root.0.join("home"))
        .env("SWARM_STATUS_TEST_ROOT", &root.0)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn git(repo: &Path, args: &[&str]) -> String {
    let result = git_command(repo)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(result.status.success(), "{args:?}: {result:?}");
    String::from_utf8(result.stdout).unwrap().trim().to_owned()
}

fn fixture(root: &Path) -> (PathBuf, PathBuf) {
    let repo = root.join("repo");
    let data = root.join("mcp");
    fs::create_dir(&repo).unwrap();
    fs::create_dir(&data).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["commit", "--allow-empty", "-qm", "base"]);
    (repo, data)
}

fn mcp(data: &Path, dir: &Path, tool: &str) -> J {
    let config = McpConfig {
        data_dir: data.to_owned(),
        app_html_path: None,
    };
    let dir = J::Str(dir.display().to_string()).to_json_string();
    let request = parse_json(&format!(
        r#"{{"id":1,"method":"tools/call","params":{{"name":"{tool}","arguments":{{"run_dir":{dir}}}}}}}"#
    )).unwrap();
    let response = parse_json(&handle_rpc_request(&config, &request).unwrap()).unwrap();
    let result = response.get("result").unwrap();
    assert_eq!(
        result.get("isError").and_then(J::as_bool),
        Some(false),
        "{result:?}"
    );
    result.clone()
}

fn field<'a>(value: &'a J, key: &str) -> &'a J {
    value
        .get(key)
        .unwrap_or_else(|| panic!("missing {key} in {value:?}"))
}

fn text<'a>(value: &'a J, key: &str) -> &'a str {
    field(value, key).as_str().unwrap()
}

fn count(value: &J, key: &str) -> u64 {
    field(value, key).as_u64().unwrap()
}

fn list<'a>(value: &'a J, key: &str) -> &'a [J] {
    field(value, key).as_arr().unwrap()
}

fn assert_views(repo: &Path, data: &Path, dir: &Path) -> J {
    let inspected = inspect(repo, &[dir.to_owned()]).unwrap().json();
    let evidence = &list(&inspected, "runs")[0];
    let projection = field(evidence, "collaboration");
    for tool in ["swarm_status", "app_poll_run"] {
        let result = mcp(data, dir, tool);
        let status = field(&result, "structuredContent");
        assert_eq!(field(status, "collaboration"), projection);
        assert_eq!(field(field(status, "state"), "collaboration"), projection);
        assert_eq!(
            field(status, "goal_verdict"),
            field(evidence, "goal_verdict")
        );
    }
    projection.clone()
}

const RUNNER: &str = r#"
set -eu
root=$1
case "$SWARM_WORKER_ID" in
    agent-1)
        if test -f prerequisite; then
            printf 'complete\n' > parent
        else
            cat > .swarm/proposal.json <<'JSON'
{"kind":"prerequisite","name":"setup","reason":"Parent needs the setup artifact","paths":["prerequisite"],"depends_on":[],"blocking":true,"revision":0}
JSON
            sh .swarm/propose .swarm/proposal.json
        fi ;;
    agent-2)
        test -f parent
        printf 'complete\n' > consumer ;;
    agent-3)
        touch "$root/parked"
        while test ! -f "$root/proceed"; do sleep 0.05; done
        printf 'ready\n' > prerequisite ;;
    *) exit 2 ;;
esac
"#;

fn options<'a>(
    repo: &'a Path,
    dir: &'a Path,
    branch: &'a str,
    tasks: &'a [String],
    runner: &'a [String],
) -> RunOptions<'a> {
    let mut opts = RunOptions::from(Run {
        repo,
        directory: dir,
        branch,
        tasks,
        runner,
        test: "true",
        jobs: Some(1),
        timeout: Some(Duration::from_secs(25)),
        test_timeout: Some(Duration::from_secs(10)),
        union: false,
        repair: false,
        protect: None,
        land: false,
        cold_gate: false,
    });
    opts.sandbox_mode = Some(SandboxMode::Off);
    opts.use_slots = false;
    opts.use_broker = false;
    opts.use_governor = false;
    opts.assist.collaboration = Collaboration::Adaptive;
    opts.assist.max_spawn = 1;
    opts
}

#[test]
fn status_explains_decisions_and_blockers() {
    isolated("status_explains_decisions_and_blockers", |root| {
        let (repo, data) = fixture(root);
        let run = data.join("run");
        let resumed = data.join("run-resume");
        let parent = root.join("parent.md");
        let consumer = root.join("consumer.md");
        fs::write(&parent, "---\nname: parent\n---\nMake the parent.\n").unwrap();
        fs::write(
            &consumer,
            "---\nname: consumer\ndepends_on: [parent]\n---\nUse the parent.\n",
        )
        .unwrap();
        let tasks = [parent.display().to_string(), consumer.display().to_string()];
        let runner = [
            "sh".into(),
            "-c".into(),
            RUNNER.into(),
            "status-test".into(),
            root.display().to_string(),
        ];
        let stop = RunContext::new(true, false);
        thread::scope(|scope| {
            let worker = scope.spawn(|| {
                run_with_context(
                    options(&repo, &run, "integration/status", &tasks, &runner),
                    &stop,
                )
            });
            let deadline = Instant::now() + Duration::from_secs(15);
            let marker = root.join("parked");
            while !marker.exists() && !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            let live = marker.exists().then(|| mcp(&data, &run, "app_poll_run"));
            stop.request_stop();
            let accepted = worker.join().unwrap().unwrap();
            assert!(!accepted);
            let live = live.expect("prerequisite worker did not start");
            let live = field(&live, "structuredContent");
            assert_eq!(field(live, "running").as_bool(), Some(true));
            assert_eq!(
                text(field(field(live, "collaboration"), "queue"), "state"),
                "running"
            );
        });
        let first = assert_views(&repo, &data, &run);
        assert_eq!(text(field(&first, "queue"), "state"), "interrupted");
        assert_eq!(count(&first, "original_tasks"), 2);
        assert_eq!(count(&first, "discovered_tasks"), 1);
        assert_eq!(count(&first, "restarts"), 0);
        assert_eq!(count(&first, "plan_revision"), 1);
        let tasks_view = list(&first, "tasks");
        assert_eq!(text(&tasks_view[2], "id"), "agent-3");
        assert_eq!(text(&tasks_view[2], "origin"), "discovered");
        assert_eq!(
            list(&tasks_view[0], "blockers"),
            &[J::Str("agent-3".into())]
        );
        let change = &list(&first, "plan_changes")[0];
        assert_eq!(text(change, "reason"), "valid new prerequisite");
        let events = list(&first, "events");
        assert!(events
            .iter()
            .any(|event| text(event, "kind") == "plan_decision"
                && text(event, "action") == "add_prerequisite"));
        assert!(events
            .windows(2)
            .all(|pair| count(&pair[0], "id") < count(&pair[1], "id")));
        assert!(inspect(&repo, std::slice::from_ref(&run))
            .unwrap()
            .text()
            .contains("blocked by agent-3"));
        let summary = parse_json(&fs::read_to_string(run.join("summary.json")).unwrap()).unwrap();
        assert_eq!(field(&summary, "collaboration"), &first);
        assert_eq!(*field(&first, "reported_cost_usd"), J::Null);

        fs::write(root.join("proceed"), "").unwrap();
        let manifest = load_run_manifest(&run).unwrap();
        let saved = load_resume_tasks(&run, &manifest).unwrap();
        assert!(resume_with_context(
            options(
                &repo,
                &resumed,
                "integration/status-resume",
                &tasks,
                &runner
            ),
            &run,
            &manifest,
            &saved,
            &RunContext::new(true, false),
        )
        .unwrap());
        let final_status = assert_views(&repo, &data, &resumed);
        assert_eq!(text(&final_status, "lineage"), text(&first, "lineage"));
        assert_eq!(list(&final_status, "events"), events);
        assert_eq!(text(field(&final_status, "queue"), "state"), "finished");
        assert_eq!(count(field(&final_status, "queue"), "completed"), 3);
        assert_eq!(count(&final_status, "restarts"), 1);
        assert!(count(&final_status, "parked_wait_ms") >= count(&first, "parked_wait_ms"));
        assert!(list(&list(&final_status, "tasks")[0], "blockers").is_empty());
        assert_eq!(
            text(field(&final_status, "publication"), "status"),
            "published"
        );
        assert_eq!(text(&final_status, "goal_verdict"), "unverified");
        assert_eq!(assert_views(&repo, &data, &run), first);
    });
}

#[test]
fn old_reports_and_private_messages_stay_safe() {
    isolated("old_reports_and_private_messages_stay_safe", |root| {
        let (repo, data) = fixture(root);
        let run = data.join("historical");
        fs::create_dir(&run).unwrap();
        let base = git(&repo, &["rev-parse", "HEAD"]);
        git(&repo, &["branch", "integration/old"]);
        save_run_manifest(
            &run,
            &RunManifest {
                repo: repo.clone(),
                base: base.clone(),
                branch: "integration/old".into(),
                test: "true".into(),
                runner: vec!["sh".into()],
                tasks: vec!["one.md".into(), "two.md".into()],
            },
        )
        .unwrap();
        fs::write(run.join("results.tsv"), format!(
            "# base\t{base}\nagent-1\tno_changes\nagent-2\tno_changes\n# published\trefs/heads/integration/old\t{base}\tverified_tip={base}\n"
        )).unwrap();
        fs::write(run.join("summary.json"), "{}").unwrap();
        assert_eq!(assert_views(&repo, &data, &run), J::Null);
        assert!(!run.join("communication").exists());

        let secret = "private-question </script>";
        let reply = "private-reply";
        let schema_secret = "private_contract_field";
        let a = StableTaskId("agent-1".into());
        let b = StableTaskId("agent-2".into());
        let aa = AttemptId("agent-1-attempt-g-1".into());
        let bb = AttemptId("agent-2-attempt-g-2".into());
        let mut journal = CommunicationJournal::open(&run).unwrap();
        let send =
            |journal: &mut CommunicationJournal, key: &str, sender, attempt, recipient, payload| {
                journal
                    .append(
                        "status-lineage",
                        sender,
                        attempt,
                        recipient,
                        RequestKey(key.into()),
                        payload,
                    )
                    .unwrap()
            };
        let question = send(
            &mut journal,
            "question",
            a.clone(),
            aa.clone(),
            Some(b.clone()),
            EventPayload::Question {
                body: secret.into(),
                thread: None,
            },
        );
        send(
            &mut journal,
            "ack",
            b.clone(),
            bb.clone(),
            None,
            EventPayload::Acknowledgement {
                event_id: question.id,
            },
        );
        let open = assert_views(&repo, &data, &run);
        assert_eq!(count(&open, "outstanding_question_count"), 1);
        send(
            &mut journal,
            "reply",
            b.clone(),
            bb.clone(),
            Some(a.clone()),
            EventPayload::Reply {
                body: reply.into(),
                thread: question.id.to_string(),
            },
        );
        send(
            &mut journal,
            "defer",
            a.clone(),
            aa.clone(),
            Some(a.clone()),
            EventPayload::PlanDecision {
                action: "defer".into(),
                required: true,
                revision: 0,
                reason: "Needs reviewed scope\u{1b}\n</script>".into(),
            },
        );
        {
            let mut agreements =
                AgreementRegistry::new(&mut journal, "status-lineage", [a.clone(), b.clone()])
                    .unwrap();
            agreements.bind(a.clone(), aa).unwrap();
            agreements.bind(b.clone(), bb).unwrap();
            agreements
                .propose(
                    &AttemptId("agent-1-attempt-g-1".into()),
                    a,
                    "api",
                    BTreeSet::from([b.clone()]),
                    0,
                    BTreeMap::from([(schema_secret.into(), "string".into())]),
                    "contract-proposal",
                )
                .unwrap();
            agreements
                .accept(
                    &AttemptId("agent-2-attempt-g-2".into()),
                    b,
                    "api",
                    1,
                    "contract-accept",
                )
                .unwrap();
        }
        fs::write(run.join("cost.json"), r#"{"total_usd":0}"#).unwrap();
        fs::write(run.join("plan-review-attempts"), "agent-1-attempt-g-1\n").unwrap();
        fs::create_dir(run.join("agent-1")).unwrap();
        fs::write(run.join("agent-1/agent.log"), secret).unwrap();
        fs::write(
            run.join("agent-1/prompt.md"),
            format!("# Your task\n{secret}"),
        )
        .unwrap();
        for seq in 0..64 {
            send(
                &mut journal,
                &format!("extra-{seq}"),
                StableTaskId("agent-1".into()),
                AttemptId("agent-1-attempt-g-1".into()),
                None,
                EventPayload::Decision {
                    accepted: true,
                    reason: "Test decision".into(),
                },
            );
        }
        // Dashboard exports must recompute collaboration from the journal
        // rather than embedding a stale or edited projection verbatim.
        fs::write(
            run.join("summary.json"),
            r#"{"collaboration":{"body":"private-summary-content"}}"#,
        )
        .unwrap();
        let projected = assert_views(&repo, &data, &run);
        assert_eq!(count(&projected, "outstanding_question_count"), 0);
        assert_eq!(count(&projected, "event_count"), 70);
        assert_eq!(list(&projected, "events").len(), 64);
        assert_eq!(count(&list(&projected, "events")[0], "id"), 7);
        assert_eq!(count(&projected, "reported_cost_usd"), 0);
        assert_eq!(count(&projected, "review_calls"), 1);
        assert_eq!(*field(&projected, "review_cost_usd"), J::Null);
        assert_eq!(count(&projected, "deferred_count"), 1);
        assert_eq!(
            count(&list(&projected, "contracts")[0], "agreed_version"),
            1
        );
        assert!(!text(&list(&projected, "deferred_work")[0], "reason").contains(char::is_control));
        let local = inspect(&repo, std::slice::from_ref(&run)).unwrap();
        let private = local.private_messages().unwrap();
        let private = private.as_arr().unwrap();
        assert_eq!(text(&private[0], "body"), secret);
        assert_eq!(text(&private[1], "body"), reply);
        let html = write_viz_html(&run, &root.join("export.html")).unwrap();
        let export = fs::read_to_string(html).unwrap();
        assert_eq!(export.matches("</script>").count(), 2);
        for output in [
            local.text(),
            local.json().to_json_string(),
            mcp(&data, &run, "swarm_status").to_json_string(),
            mcp(&data, &run, "app_poll_run").to_json_string(),
            mcp(&data, &run, "swarm_pr").to_json_string(),
            export,
        ] {
            for forbidden in [
                "private-question",
                reply,
                schema_secret,
                "private-summary-content",
            ] {
                assert!(!output.contains(forbidden), "leaked {forbidden}");
            }
        }

        save_manifest_extra(&run, "branch_final_check", "passed").unwrap();
        fs::write(run.join("branch-final-check.log"), "").unwrap();
        assert_eq!(
            text(&assert_views(&repo, &data, &run), "goal_verdict"),
            "verified"
        );
        fs::write(
            run.join("communication/journal/00000000000000000001.json"),
            "{+",
        )
        .unwrap();
        let bad = assert_views(&repo, &data, &run);
        assert_eq!(text(&bad, "state"), "unavailable");
        assert!(text(&bad, "diagnostic").contains("journal"));
        let broken = inspect(&repo, &[run]).unwrap();
        assert_eq!(broken.runs[0].goal_verdict, "unverified");
        assert!(broken.private_messages().is_err());
    });
}
