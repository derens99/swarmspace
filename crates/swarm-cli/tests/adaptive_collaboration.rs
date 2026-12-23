//! Scripted adaptive runs exercise the real CLI, queue, Git and gates.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

use swarm_queue::process::git_command;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "swarm-adaptive-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let fixture = Self(root);
        fs::create_dir(&fixture.0).unwrap();
        fs::create_dir(fixture.0.join("repo")).unwrap();
        fixture.git(&["init", "-q", "-b", "main"]);
        fixture.git(&["config", "user.name", "Swarm Test"]);
        fixture.git(&["config", "user.email", "test@example.com"]);
        fixture.git(&["config", "commit.gpgsign", "false"]);
        fixture.write("repo/README", "test repository\n");
        fixture.git(&["add", "README"]);
        fixture.git(&["commit", "-qm", "base"]);
        fixture
    }

    fn write(&self, path: &str, text: &str) {
        fs::write(self.0.join(path), text).unwrap();
    }

    fn git(&self, args: &[&str]) -> String {
        let out = git_command(&self.0.join("repo"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}\n{}", rendered(&out));
        String::from_utf8(out.stdout).unwrap()
    }

    fn swarm(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .env("SWARM_TEST_ROOT", &self.0)
            .env_remove("SWARM_WORKER_ID")
            .env_remove("SWARM_WORKER_INDEX")
            .args(args)
            .output()
            .unwrap()
    }

    fn task(&self, name: &str, dependencies: &str) -> String {
        let file = format!("{name}.md");
        self.write(
            &file,
            &format!("---\nname: {name}\ndepends_on: [{dependencies}]\n---\nDo {name}.\n"),
        );
        file
    }

    fn run(&self, options: &[&str], tasks: &[&str], runner: &str) -> Output {
        let mut args = vec![
            "run",
            "repo",
            "integration/adaptive",
            "run",
            "true",
            "--jobs",
            "1",
            "--timeout",
            "15",
            "--no-slots",
            "--no-governor",
            "--no-broker",
            "--no-auto-merge",
        ];
        args.extend(options);
        args.extend(tasks);
        args.extend(["--", "sh", "-ec", runner]);
        self.swarm(&args)
    }

    fn report(&self, dir: &str) -> String {
        fs::read_to_string(self.0.join(dir).join("results.tsv")).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rendered(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[test]
fn adaptive_goal_discovers_missing_work() {
    let f = Fixture::new();
    let runner = r#"
set -eu
if [ -z "${SWARM_WORKER_ID:-}" ]; then
    cat <<'TASK'
=== TASK: endpoint ===
---
name: endpoint
depends_on: []
---
Add a login endpoint.
TASK
    exit
fi
case "$SWARM_WORKER_ID" in
    agent-1)
        if [ -f limiter ]; then
            test -s .swarm/rescue.patch
            git apply .swarm/rescue.patch
            grep -q 'add_prerequisite at revision 1' < /dev/stdin
            printf 'limited\n' >> endpoint
        else
            printf 'login\n' > endpoint
            cat > .swarm/proposal.json <<'JSON'
{"kind":"prerequisite","name":"rate-limiter","reason":"The endpoint needs a rate limiter before it can safely accept login requests","paths":["limiter"],"depends_on":[],"blocking":true,"revision":0}
JSON
            sh .swarm/propose .swarm/proposal.json
        fi ;;
    agent-2)
        grep -q 'add_prerequisite at revision 1' < /dev/stdin
        test ! -e endpoint
        printf '60\n' > limiter ;;
    *) exit 12 ;;
esac
"#;
    let out = f.swarm(&[
        "goal",
        "Add a rate-limited login endpoint",
        "repo",
        "--execute",
        "--collaboration",
        "adaptive",
        "--jobs",
        "1",
        "--max-tasks",
        "1",
        "--no-auto-merge",
        "--out-dir",
        "plan",
        "--test",
        "if test -e endpoint; then test -e limiter && grep -qx limited endpoint; fi",
        "--final-check",
        "test -s endpoint && grep -qx 60 limiter",
        "--",
        "sh",
        "-c",
        runner,
    ]);
    assert!(out.status.success(), "{}", rendered(&out));
    let report = f.report("plan-run");
    assert!(report.contains("add_prerequisite\t1"), "{report}");
    let branch = f.git(&[
        "for-each-ref",
        "--format=%(refname:short)",
        "refs/heads/swarm/",
    ]);
    assert_eq!(
        f.git(&["show", &format!("{}:endpoint", branch.trim())]),
        "login\nlimited\n"
    );
    assert_eq!(
        f.git(&["show", &format!("{}:limiter", branch.trim())]),
        "60\n"
    );
    assert!(fs::read_dir(f.0.join("plan-run/spawned")).unwrap().count() >= 1);
}

#[test]
fn existing_task_becomes_prerequisite() {
    let f = Fixture::new();
    let caller = f.task("caller", "");
    let service = f.task("service", "");
    let out = f.run(
        &[
            "--collaboration",
            "adaptive",
            "--max-spawn",
            "0",
            "--final-check",
            "test -s service && test -s client",
        ],
        &[&caller, &service],
        r#"
case "$SWARM_WORKER_ID" in
    agent-1)
        if test -f service; then
            grep -q 'add_dependency at revision 1'
            echo ready > client
        else
            sh .swarm/blocked-on agent-2
        fi ;;
    agent-2)
        grep -q 'add_dependency at revision 1'
        echo ready > service ;;
esac
"#,
    );
    assert!(out.status.success(), "{}", rendered(&out));
    assert!(f.report("run").contains("add_dependency\t1"));
    assert!(f
        .git(&["show", "integration/adaptive:client"])
        .contains("ready"));

    let cycle = Fixture::new();
    cycle.write(
        "repo/swarm.toml",
        "[worker]\ncollaboration = \"adaptive\"\nmax_spawn = 0\n",
    );
    let caller = cycle.task("caller", "");
    let service = cycle.task("service", "caller");
    let independent = cycle.task("independent", "");
    let out = cycle.run(
        &[],
        &[&caller, &service, &independent],
        r#"
case "$SWARM_WORKER_ID" in
    agent-1) echo unpublished > client; sh .swarm/blocked-on service ;;
    agent-2) exit 98 ;;
    agent-3) echo verified > independently-verified ;;
esac
"#,
    );
    assert!(!out.status.success(), "{}", rendered(&out));
    let report = cycle.report("run");
    assert!(report.contains("dependency cycle"), "{report}");
    assert!(report.contains("review_required"), "{report}");
    assert_eq!(cycle.git(&["branch", "--list", "integration/adaptive"]), "");
}

#[test]
fn optional_review_respects_limits() {
    let f = Fixture::new();
    f.write("reviewer", "#!/bin/sh\ncat >/dev/null\nexit 1\n");
    fs::set_permissions(f.0.join("reviewer"), fs::Permissions::from_mode(0o700)).unwrap();
    let executable = f.0.join("reviewer");
    let tasks: Vec<_> = (1..=7).map(|i| f.task(&format!("task-{i}"), "")).collect();
    let task_args: Vec<_> = tasks.iter().map(String::as_str).collect();
    let out = f.run(
        &["--collaboration", "adaptive", "--plan-reviewer", executable.to_str().unwrap(), "--max-spawn", "1"],
        &task_args,
        r#"
case "$SWARM_WORKER_ID" in
    agent-8) echo follow-up > telemetry; exit ;;
esac
echo done > "$SWARM_WORKER_ID"
kind=follow_up
blocking=false
revision=$(cat .swarm/plan-revision)
case "$SWARM_WORKER_ID" in
    agent-1) reason="An attempt to change extra scope"; paths='["../escape"]' ;;
    agent-5)
        cat > .swarm/follow-up.md <<'TASK'
---
name: telemetry
paths: [telemetry]
depends_on: [parent]
---
Add an optional telemetry module.
TASK
        sh .swarm/spawn .swarm/follow-up.md
        exit ;;
    agent-6) reason="Add one more optional module"; paths='["excess-module"]' ;;
    agent-7) kind=prerequisite; blocking=true; reason=""; paths='["required-module"]' ;;
    *) reason=""; paths='["optional-module"]' ;;
esac
printf '{"kind":"%s","name":"extra","reason":"%s","paths":%s,"depends_on":[],"blocking":%s,"revision":%s}\n' "$kind" "$reason" "$paths" "$blocking" "$revision" > .swarm/proposal.json
sh .swarm/propose .swarm/proposal.json
"#,
    );
    assert!(!out.status.success(), "{}", rendered(&out));
    let report = f.report("run");
    assert!(report.contains("add_follow_up\t1"), "{report}");
    assert!(report.contains("no task slots remain"), "{report}");
    assert!(report.contains("scope"), "{report}");
    assert_eq!(
        report.matches("reviewer unavailable or timed out").count(),
        3,
        "{report}"
    );
    assert!(
        report.contains("three review attempts already used"),
        "{report}"
    );
    assert!(report.contains("review_required"), "{report}");
    assert!(report.contains("# plan_review\tagent-7"), "{report}");
    assert!(!report.contains("# plan_review\tagent-6"), "{report}");
    let saved = fs::read_to_string(f.0.join("run/plan-review-attempts")).unwrap();
    assert_eq!(saved.lines().count(), 3);
    let resumed = f.swarm(&["resume", "run", "--no-auto-merge"]);
    assert!(!resumed.status.success(), "{}", rendered(&resumed));
    let retry_report = f.report("run-resume");
    assert!(
        retry_report.contains("three review attempts already used"),
        "{retry_report}"
    );
    assert!(retry_report.contains("review_required"), "{retry_report}");
    assert_eq!(
        fs::read_to_string(f.0.join("run-resume/plan-review-attempts")).unwrap(),
        saved
    );
}

#[test]
fn unsupported_modes_fail_before_dispatch() {
    let f = Fixture::new();
    let task = f.task("work", "");
    let runner = "touch \"$SWARM_TEST_ROOT/dispatched\"";
    for flag in ["--land", "--hedge"] {
        let out = f.run(&["--collaboration", "adaptive", flag], &[&task], runner);
        assert!(
            !out.status.success() && rendered(&out).contains(flag),
            "{}",
            rendered(&out)
        );
    }
    let out = f.run(
        &["--collaboration", "messages", "--plan-reviewer", "reviewer"],
        &[&task],
        runner,
    );
    assert!(
        !out.status.success() && rendered(&out).contains("--plan-reviewer"),
        "{}",
        rendered(&out)
    );
    for flags in [&[][..], &["--execute", "--policy", "missing-policy"][..]] {
        let mut args = vec!["goal", "Do work", "repo", "--collaboration", "adaptive"];
        args.extend(flags);
        args.extend(["--", "sh", "-c", runner]);
        let out = f.swarm(&args);
        assert!(
            !out.status.success() && rendered(&out).contains("--collaboration"),
            "{}",
            rendered(&out)
        );
    }
    assert!(!f.0.join("dispatched").exists());
}

#[test]
fn ordinary_and_adaptive_reports_include_final_verification_and_exclude_private_output() {
    use swarm_queue::json::parse_json;
    for mode in ["off", "adaptive"] {
        let f = Fixture::new();
        let task = f.task("writer", "");
        let out = f.run(
            &["--collaboration", mode, "--final-check", "test -f output"],
            &[&task],
            r#"echo '{"type":"item.completed","item":{"type":"reasoning","id":"a","text":"private-sentinel"}}'
               echo '{"type":"item.started","item":{"type":"file_change","id":"b"}}'
               echo done >output"#,
        );
        assert!(out.status.success(), "{}", rendered(&out));
        let root = f.0.join("run");
        let saved = fs::read_to_string(root.join("progress.json")).unwrap();
        let projection = parse_json(&saved).unwrap();
        assert_eq!(projection.get("live").unwrap().as_bool(), Some(false));
        assert_eq!(projection.get("landed").unwrap().as_u64(), Some(1));
        let events = fs::read_to_string(root.join("events.jsonl")).unwrap();
        assert!(events.contains("Final check"));
        assert!(events.contains("final_end"));
        let html = fs::read_to_string(root.join("blocks.html")).unwrap();
        assert!(html.contains("Run activity"));
        for record in [events, saved, html] {
            assert!(!record.contains("private-sentinel"));
        }
    }
}
