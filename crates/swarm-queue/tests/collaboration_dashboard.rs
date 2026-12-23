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
use swarm_queue::json::{parse_json, JsonVal as J};
use swarm_queue::lifecycle::{
    load_resume_tasks, load_run_manifest, save_run_manifest, RunManifest,
};
use swarm_queue::mcp::{handle_rpc_request, McpConfig};
use swarm_queue::process::git_command;
use swarm_queue::viz::{load_run_state_json, write_viz_html};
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
    if let Some(root) = std::env::var_os("SWARM_DASHBOARD_TEST_ROOT") {
        work(Path::new(&root));
        return;
    }
    let root = std::env::temp_dir().join(format!("swarm-dashboard-{}-{test}", process::id()));
    fs::create_dir(&root).unwrap();
    let root = Scratch(root.canonicalize().unwrap());
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!("collaboration_dashboard::{test}"),
            "--nocapture",
        ])
        .env("SWARM_HOME", root.0.join("home"))
        .env("SWARM_DASHBOARD_TEST_ROOT", &root.0)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn repo(root: &Path) -> PathBuf {
    let path = root.join("repo");
    fs::create_dir(&path).unwrap();
    for args in [
        &["init", "-q"][..],
        &["commit", "--allow-empty", "-qm", "base"],
    ] {
        git(&path, args);
    }
    path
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

fn field<'a>(value: &'a J, key: &str) -> &'a J {
    value
        .get(key)
        .unwrap_or_else(|| panic!("missing {key} in {value:?}"))
}

fn number(value: &J, key: &str) -> u64 {
    field(value, key).as_u64().unwrap()
}

fn entries<'a>(value: &'a J, key: &str) -> &'a [J] {
    field(value, key).as_arr().unwrap()
}

fn poll(run: &Path) -> J {
    let config = McpConfig {
        data_dir: run.parent().unwrap().to_owned(),
        app_html_path: None,
    };
    let dir = J::Str(run.display().to_string()).to_json_string();
    let request = parse_json(&format!(
        r#"{{"id":1,"method":"tools/call","params":{{"name":"app_poll_run","arguments":{{"run_dir":{dir}}}}}}}"#
    ))
    .unwrap();
    let reply = parse_json(&handle_rpc_request(&config, &request).unwrap()).unwrap();
    let result = field(&reply, "result");
    assert_eq!(field(result, "isError").as_bool(), Some(false));
    field(result, "structuredContent").clone()
}

fn saved(run: &Path) -> (String, J) {
    let path = write_viz_html(run, &run.join("blocks.html")).unwrap();
    let html = fs::read_to_string(path).unwrap();
    assert!(html.contains("const __LIVE_SERVE__ = false;"));
    assert!(html.contains("const POLL_MS = 0;"));
    assert!(html.contains("id=\"collaboration-activity\" tabindex=\"-1\""));
    assert!(html.contains("id=\"collaboration-thread-filter\""));
    let data = html
        .split_once(r#"<script type="application/json" id="swarm-data">"#)
        .unwrap()
        .1
        .split_once("</script>")
        .unwrap()
        .0;
    let snapshot = parse_json(data).unwrap();
    (html, snapshot)
}

const RUNNER: &str = r#"
set -eu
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
        touch "$1/parked"
        while test ! -f "$1/proceed"; do sleep 0.05; done
        printf 'ready\n' > prerequisite ;;
    *) exit 2 ;;
esac
"#;

#[test]
fn live_and_saved_views_explain_plan_changes() {
    let app = include_str!("../../../plugins/antigravity/app/dist/blocks-app.html");
    assert!(app.contains(include_str!("../src/dashboard.js")));
    assert!(app.contains(include_str!("../src/dashboard.css")));
    isolated("live_and_saved_views_explain_plan_changes", |root| {
        let repo = repo(root);
        let run = root.join("run");
        let resumed = root.join("resumed");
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
            "dashboard".into(),
            root.display().to_string(),
        ];
        let options = |directory, branch| {
            let mut options = RunOptions::from(Run {
                repo: &repo,
                directory,
                branch,
                tasks: &tasks,
                runner: &runner,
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
            options.sandbox_mode = Some(SandboxMode::Off);
            options.use_slots = false;
            options.use_broker = false;
            options.use_governor = false;
            options.assist.collaboration = Collaboration::Adaptive;
            options.assist.max_spawn = 1;
            options
        };
        let stop = RunContext::new(true, false);
        let live = thread::scope(|scope| {
            let worker =
                scope.spawn(|| run_with_context(options(&run, "integration/dashboard"), &stop));
            let deadline = Instant::now() + Duration::from_secs(15);
            let marker = root.join("parked");
            while !marker.exists() && !worker.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            let snapshot = marker.exists().then(|| poll(&run));
            stop.request_stop();
            assert!(!worker.join().unwrap().unwrap());
            snapshot.expect("prerequisite worker did not start")
        });
        assert_eq!(field(&live, "running").as_bool(), Some(true));
        let progress = field(field(field(&live, "state"), "dashboard"), "progress");
        let phases = entries(progress, "tasks");
        assert_eq!(phases.len(), 3);
        assert_eq!(field(&phases[0], "phase").as_str(), Some("Blocked"));
        assert!(field(&phases[0], "waiting")
            .as_str()
            .unwrap()
            .contains("agent-3"));
        assert_eq!(field(&phases[2], "task").as_str(), Some("setup"));
        let active = field(field(&live, "state"), "collaboration");
        assert_eq!(field(&live, "collaboration"), active);
        assert_eq!(number(active, "original_tasks"), 2);
        assert_eq!(number(active, "discovered_tasks"), 1);
        assert_eq!(number(active, "plan_revision"), 1);
        let graph = entries(active, "tasks");
        assert_eq!(entries(&graph[0], "blockers"), &[J::Str("agent-3".into())]);
        assert_eq!(field(&graph[2], "origin").as_str(), Some("discovered"));
        let plan = &entries(active, "plan_changes")[0];
        assert_eq!(
            field(plan, "reason").as_str(),
            Some("valid new prerequisite")
        );
        assert_eq!(
            field(field(plan, "parked"), "blocker_id").as_str(),
            Some("agent-3")
        );

        let (_, before) = saved(&run);
        let before = field(&before, "collaboration");
        assert_eq!(
            field(field(before, "queue"), "state").as_str(),
            Some("interrupted")
        );
        assert_eq!(entries(before, "events"), entries(active, "events"));

        fs::write(root.join("proceed"), "").unwrap();
        let manifest = load_run_manifest(&run).unwrap();
        let tasks = load_resume_tasks(&run, &manifest).unwrap();
        assert!(resume_with_context(
            options(&resumed, "integration/dashboard-resumed"),
            &run,
            &manifest,
            &tasks,
            &RunContext::new(true, false),
        )
        .unwrap());
        let (_, after) = saved(&resumed);
        assert_eq!(
            after,
            parse_json(&load_run_state_json(&resumed).unwrap()).unwrap()
        );
        let after = field(&after, "collaboration");
        assert_eq!(field(after, "lineage"), field(before, "lineage"));
        assert_eq!(number(after, "restarts"), 1);
        assert!(number(after, "parked_wait_ms") >= number(before, "parked_wait_ms"));
        assert_eq!(*field(after, "reported_cost_usd"), J::Null);
        assert!(entries(&entries(after, "tasks")[0], "blockers").is_empty());
        assert_eq!(number(after, "outstanding_question_count"), 0);
        let events = entries(after, "events");
        assert!(events.starts_with(entries(before, "events")));
        assert!(events
            .windows(2)
            .all(|pair| number(&pair[0], "id") < number(&pair[1], "id")));
        let decision = events
            .iter()
            .find(|event| {
                field(event, "kind").as_str() == Some("plan_decision")
                    && field(event, "action").as_str() == Some("add_prerequisite")
            })
            .unwrap();
        assert_eq!(field(decision, "task_id").as_str(), Some("agent-1"));
        assert!(field(decision, "recipient_id").as_str().is_some());
        assert!(number(decision, "timestamp_ms") > 0);
    });
}

#[test]
fn untrusted_messages_remain_inert() {
    isolated("untrusted_messages_remain_inert", |root| {
        let repo = repo(root);
        let run = root.join("historical");
        fs::create_dir(&run).unwrap();
        let base = git(&repo, &["rev-parse", "HEAD"]);
        save_run_manifest(
            &run,
            &RunManifest {
                repo,
                base: base.clone(),
                branch: "integration/historical".into(),
                test: "true".into(),
                runner: vec!["sh".into()],
                tasks: vec!["one.md".into(), "two.md".into()],
            },
        )
        .unwrap();
        fs::write(run.join("results.tsv"), format!("# base\t{base}\n")).unwrap();
        fs::write(
            run.join("summary.json"),
            r#"{"collaboration":{"body":"stale-private-projection"}}"#,
        )
        .unwrap();
        assert_eq!(*field(&saved(&run).1, "collaboration"), J::Null);
        assert_eq!(*field(&poll(&run), "collaboration"), J::Null);

        let a = StableTaskId("agent-1".into());
        let b = StableTaskId("agent-2".into());
        let aa = AttemptId("agent-1-attempt-g-1".into());
        let bb = AttemptId("agent-2-attempt-g-2".into());
        let mut journal = CommunicationJournal::open(&run).unwrap();
        assert!(entries(field(&saved(&run).1, "collaboration"), "events").is_empty());
        let attack = r#"</script><img src=x onerror="alert(1)">&"#;
        let secret = format!("private-body {attack}");
        let append_question = |journal: &mut CommunicationJournal| {
            journal
                .append(
                    "dashboard-lineage",
                    a.clone(),
                    aa.clone(),
                    Some(b.clone()),
                    RequestKey("question".into()),
                    EventPayload::Question {
                        body: secret.clone(),
                        thread: None,
                    },
                )
                .unwrap()
        };
        let question = append_question(&mut journal);
        assert_eq!(append_question(&mut journal).id, question.id);
        journal
            .append(
                "dashboard-lineage",
                b.clone(),
                bb.clone(),
                None,
                RequestKey("ack".into()),
                EventPayload::Acknowledgement {
                    event_id: question.id,
                },
            )
            .unwrap();
        {
            let mut contracts =
                AgreementRegistry::new(&mut journal, "dashboard-lineage", [a.clone(), b.clone()])
                    .unwrap();
            contracts.bind(a.clone(), aa.clone()).unwrap();
            contracts.bind(b.clone(), bb.clone()).unwrap();
            contracts
                .propose(
                    &aa,
                    a.clone(),
                    "api",
                    BTreeSet::from([b.clone()]),
                    0,
                    BTreeMap::from([("private-schema-field".into(), "string".into())]),
                    "proposal",
                )
                .unwrap();
            contracts
                .accept(&bb, b.clone(), "api", 1, "accept")
                .unwrap();
        }
        let initial = poll(&run);
        let initial = field(&initial, "collaboration");
        assert_eq!(number(initial, "event_count"), 4);
        assert_eq!(
            number(&entries(initial, "events")[1], "thread_id"),
            question.id
        );
        assert_eq!(
            field(&entries(initial, "events")[1], "recipient_id").as_str(),
            Some("agent-1")
        );
        assert_eq!(
            entries(&entries(initial, "events")[2], "recipient_ids"),
            &[J::Str("agent-2".into())]
        );
        assert_eq!(
            number(&entries(initial, "contracts")[0], "agreed_version"),
            1
        );
        assert_eq!(number(initial, "outstanding_question_count"), 1);
        journal
            .append(
                "dashboard-lineage",
                b.clone(),
                bb,
                Some(a.clone()),
                RequestKey("reply".into()),
                EventPayload::Reply {
                    body: "private-reply".into(),
                    thread: question.id.to_string(),
                },
            )
            .unwrap();
        let (thread_html, thread_snapshot) = saved(&run);
        let thread_projection = field(&thread_snapshot, "collaboration");
        let reply = &entries(thread_projection, "events")[4];
        assert_eq!(number(reply, "thread_id"), question.id);
        assert_eq!(field(reply, "task_id").as_str(), Some("agent-2"));
        assert_eq!(field(reply, "recipient_id").as_str(), Some("agent-1"));
        assert_eq!(number(thread_projection, "outstanding_question_count"), 0);
        assert!(!thread_html.contains("private-reply"));
        assert!(!thread_html.contains("private-body"));
        fs::write(run.join("cost.json"), r#"{"total_usd":0}"#).unwrap();
        fs::create_dir(run.join("agent-1")).unwrap();
        fs::write(run.join("agent-1/agent.log"), &secret).unwrap();
        for seq in 0..70 {
            journal
                .append(
                    "dashboard-lineage",
                    a.clone(),
                    aa.clone(),
                    Some(b.clone()),
                    RequestKey(format!("decision-{seq}")),
                    EventPayload::Decision {
                        accepted: false,
                        reason: format!("Needs review {attack}"),
                    },
                )
                .unwrap();
        }
        let live = poll(&run);
        let (html, snapshot) = saved(&run);
        let projection = field(&snapshot, "collaboration");
        assert_eq!(field(&live, "collaboration"), projection);
        assert_eq!(number(projection, "event_count"), 75);
        assert_eq!(number(projection, "reported_cost_usd"), 0);
        let events = entries(projection, "events");
        assert_eq!(events.len(), 64);
        assert_eq!(number(&events[0], "id"), 12);
        assert_eq!(field(&events[0], "accepted").as_bool(), Some(false));
        assert_eq!(
            field(&events[0], "reason").as_str(),
            Some(format!("Needs review {attack}").as_str())
        );
        assert_eq!(html.matches("</script>").count(), 2);
        assert!(html.contains(r#"\u003c/script\u003e\u003cimg"#));
        for private in [
            "private-body",
            "private-schema-field",
            "stale-private-projection",
        ] {
            assert!(!html.contains(private));
            assert!(!live.to_json_string().contains(private));
        }
        assert!(!html.contains(attack));
    });
}
