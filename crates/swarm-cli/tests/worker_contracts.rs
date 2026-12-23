use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use swarm_queue::communication::{CommunicationJournal, EventPayload};
use swarm_queue::process::git_command;

const RUNNER: &str = r#"
set -eu
cat > .swarm/test-prompt
sed '/^### SCRIPT$/,$d' .swarm/test-prompt > .swarm/test-preamble
{
    cat "$TEST_STATE/helpers.sh"
    sed -n '/^### SCRIPT$/,$p' .swarm/test-prompt | sed '1d'
} | sh -eu
"#;

const HELPERS: &str = r#"
wait_for() {
    i=0
    until [ -f "$TEST_STATE/$1" ]; do
        i=$((i + 1))
        [ "$i" -lt 300 ] || { echo "timed out waiting for $1" >&2; return 1; }
        sleep 0.05
    done
}
schema() {
    printf '{"consumers":["web","mobile"],"fields":{"%s":"string"},"base_version":%s}\n' "$1" "$2" > .swarm/login-schema.json
    sh .swarm/contract propose login-response .swarm/login-schema.json
}
contract() { sh .swarm/contract "$@" ; }
"#;

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "swarm-worker-contracts-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        let this = Self(root.canonicalize().unwrap());
        fs::create_dir(this.0.join("repo")).unwrap();
        pass(&this.git(&["init", "-q", "-b", "main"]));
        pass(&this.git(&[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
            "--allow-empty",
        ]));
        this.put("runner.sh", RUNNER);
        this.put("helpers.sh", HELPERS);
        this
    }

    fn put(&self, name: &str, content: &str) {
        fs::write(self.0.join(name), content).unwrap();
    }

    fn task(&self, name: &str, dependencies: &str, extra: &str, script: &str) {
        self.put(
            &format!("{name}.md"),
            &format!(
                "---\nname: {name}\ndepends_on: [{dependencies}]\n{extra}---\n### SCRIPT\n{script}\n"
            ),
        );
    }

    fn git(&self, args: &[&str]) -> Output {
        git_command(&self.0.join("repo"))
            .args(args)
            .output()
            .unwrap()
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_swarm"));
        command
            .current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .env("TEST_STATE", &self.0)
            .env_remove("SWARM_WORKER_ID")
            .env_remove("SWARM_WORKER_INDEX");
        command
    }

    fn run(&self, gate: &str, extra: &[&str]) -> Command {
        let mut command = self.command();
        command
            .args([
                "run",
                "repo",
                "integration/contracts",
                "run",
                gate,
                "--timeout",
                "20",
                "--no-slots",
                "--no-broker",
                "--no-governor",
                "--collaboration",
                "messages",
                "--jobs",
                "3",
            ])
            .args(extra)
            .args(["backend.md", "web.md", "mobile.md", "--", "sh"])
            .arg(self.0.join("runner.sh"));
        command
    }

    fn results(&self, run: &str) -> String {
        fs::read_to_string(self.0.join(run).join("results.tsv")).unwrap()
    }

    fn events(&self, run: &str) -> Vec<(String, u64)> {
        CommunicationJournal::open(self.0.join(run))
            .unwrap()
            .events()
            .iter()
            .filter_map(|event| match &event.payload {
                EventPayload::Agreement {
                    action, revision, ..
                } => Some((action.clone(), *revision)),
                _ => None,
            })
            .collect()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn pass(out: &Output) {
    assert!(out.status.success(), "{out:?}");
}

#[test]
fn schema_changes_reach_all_consumers() {
    let f = Fixture::new();
    f.put(
        "outside.json",
        r#"{"consumers":["web","mobile"],"fields":{"user_id":"string"}}"#,
    );
    f.task(
        "backend",
        "",
        "",
        r#"
ln -s "$TEST_STATE/outside.json" .swarm/outside.json
if contract propose login-response .swarm/outside.json > .swarm/link-result 2>&1; then exit 9; fi
grep -F '.swarm/outside.json' .swarm/link-result
schema user_id 0 | grep -F 'revision 1'
touch "$TEST_STATE/first"
wait_for web-accepted
wait_for mobile-accepted
contract show login-response | grep -F 'last agreed 1'
schema userId 1 | grep -F 'revision 2'
touch "$TEST_STATE/second"
wait_for web-rejected
contract show login-response | grep -F 'Existing clients need user_id'
sh .swarm/inbox | grep -F 'revision 2 rejected'
wait_for mobile-saw-rejection
schema userId 1 | grep -F 'revision 3'
printf '{"consumers":["web","mobile"],"fields":{"user_id":"string"},"base_version":1,"supersedes":3}\n' > .swarm/login-schema.json
contract propose login-response .swarm/login-schema.json | grep -F 'revision 4'
touch "$TEST_STATE/third"
wait_for web-final
wait_for mobile-final
contract show login-response | grep -F 'last agreed 4'
printf '{"user_id":"42"}\n' > login.json
"#,
    );
    f.task(
        "web",
        "",
        "",
        r#"
wait_for first
contract show login-response | grep -F 'user_id: string'
contract accept login-response 1
touch "$TEST_STATE/web-accepted"
wait_for second
sh .swarm/check | grep -F 'revision 2 requires review'
contract show login-response | grep -F 'userId: string'
if contract accept login-response 1 > .swarm/stale 2>&1; then exit 9; fi
grep -F 'current revision is 2' .swarm/stale
contract reject login-response 2 'Existing clients need user_id'
touch "$TEST_STATE/web-rejected"
wait_for third
sh .swarm/inbox | grep -F 'revision 4 requires review'
if contract accept login-response 3 > .swarm/superseded 2>&1; then exit 9; fi
grep -F 'current revision is 4' .swarm/superseded
contract accept login-response 4
touch "$TEST_STATE/web-final"
printf 'user_id\n' > web-fields
"#,
    );
    f.task(
        "mobile",
        "",
        "",
        r#"
wait_for first
sh .swarm/inbox | grep -F 'revision 1 requires review'
contract accept login-response 1
touch "$TEST_STATE/mobile-accepted"
wait_for second
sh .swarm/inbox | grep -F 'userId: string'
wait_for web-rejected
sh .swarm/inbox | grep -F 'Existing clients need user_id'
touch "$TEST_STATE/mobile-saw-rejection"
wait_for third
contract show login-response | grep -F 'user_id: string'
contract accept login-response 4
touch "$TEST_STATE/mobile-final"
printf 'user_id\n' > mobile-fields
"#,
    );
    let out = f.run("true", &["--check", "true"]).output().unwrap();
    assert!(out.status.success(), "{out:?}\n{}", f.results("run"));
    for (path, content) in [
        ("login.json", "{\"user_id\":\"42\"}\n"),
        ("web-fields", "user_id\n"),
        ("mobile-fields", "user_id\n"),
    ] {
        let result = f.git(&["show", &format!("integration/contracts:{path}")]);
        pass(&result);
        assert_eq!(result.stdout, content.as_bytes());
    }
    let events = f.events("run");
    assert_eq!(
        events
            .iter()
            .filter(|(action, version)| action == "accept" && *version == 1)
            .count(),
        2
    );
    assert!(!events.contains(&("accept".into(), 2)));
    assert!(events.contains(&("reject".into(), 2)));
    assert_eq!(
        events
            .iter()
            .filter(|(action, version)| action == "accept" && *version == 4)
            .count(),
        2
    );
    assert!(events.contains(&("supersede".into(), 4)));
    assert!(!events.contains(&("accept".into(), 3)));
}

#[test]
fn disagreement_survives_resume() {
    let f = Fixture::new();
    f.task(
        "backend",
        "",
        "",
        r#"
if [ -f "$TEST_STATE/resume" ]; then
    grep -F 'Owner action: resolve the disagreement' .swarm/test-preamble
    if sh .swarm/inbox | grep -F 'contract update from agent-2: Interface agreement login-response revision 2 rejected'; then exit 9; fi
    contract show login-response | grep -F 'Keep user_id'
    printf '{"user_id":"42"}\n' > login.json
    exit 0
fi
schema user_id 0
touch "$TEST_STATE/first"
wait_for web-accepted
wait_for mobile-accepted
sh .swarm/agents | grep -F 'mobile (finished)'
schema userId 1 | grep -F 'already finished'
touch "$TEST_STATE/second"
wait_for rejected
rejection_id=$(sh .swarm/inbox | awk '/contract update .* revision 2 rejected/ {print $2}')
test -n "$rejection_id"
sh .swarm/ack "$rejection_id"
touch "$TEST_STATE/acked"
sleep 30
"#,
    );
    f.task(
        "web",
        "mobile",
        "",
        r#"
if [ -f "$TEST_STATE/resume" ]; then
    grep -F 'revision 2 rejected' .swarm/test-preamble
    contract show login-response | grep -F 'last agreed 1'
    touch web-fields
    exit 0
fi
grep -F 'consumer action: accept or reject this exact revision' .swarm/test-preamble
contract accept login-response 1
touch "$TEST_STATE/web-accepted"
wait_for second
contract reject login-response 2 'Keep user_id'
touch "$TEST_STATE/rejected"
sleep 30
"#,
    );
    f.task(
        "mobile",
        "",
        "",
        r#"
test ! -f "$TEST_STATE/resume"
wait_for first
contract accept login-response 1
touch "$TEST_STATE/mobile-accepted"
touch mobile-fields
"#,
    );
    let mut child = f
        .run("true", &[])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while !f.0.join("acked").exists() {
        if child.try_wait().unwrap().is_some() {
            panic!(
                "run exited before the rejection: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        if Instant::now() >= deadline {
            child.kill().unwrap();
            let out = child.wait_with_output().unwrap();
            panic!(
                "waiting for committed rejection: {out:?}\n{}",
                f.results("run")
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
    assert!(Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap()
        .success());
    assert!(!child.wait_with_output().unwrap().status.success());
    let journal = f.events("run");
    assert!(journal.contains(&("reject".into(), 2)));

    f.put("resume", "");
    let out = f.command().args(["resume", "run"]).output().unwrap();
    let results = f.results("run-resume");
    assert!(!out.status.success(), "{out:?}");
    assert!(results.contains("review_required"), "{out:?}\n{results}");
    assert!(results.contains("web rejected (Keep user_id)"), "{results}");
    assert!(
        results.contains("mobile closed without acceptance"),
        "{results}"
    );
    assert_eq!(journal, f.events("run-resume"));
    for branch in ["integration/contracts", "integration/contracts-resume"] {
        assert!(!f
            .git(&[
                "show-ref",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}")
            ])
            .status
            .success());
    }
    let inspect = f
        .command()
        .args(["inspect", "repo", "--run", "run-resume", "--json"])
        .output()
        .unwrap();
    pass(&inspect);
    assert!(
        String::from_utf8_lossy(&inspect.stdout).contains("review_required"),
        "{inspect:?}"
    );
    assert!(
        results
            .lines()
            .any(|line| line.starts_with("# task_final\tagent-1\tverified\t")),
        "{results}"
    );
    assert!(
        results
            .lines()
            .any(|line| line.starts_with("# task_final\tagent-2\tverified\t")),
        "{results}"
    );
    let retry = f.command().args(["resume", "run-resume"]).output().unwrap();
    assert!(!retry.status.success(), "{retry:?}");
    assert!(
        String::from_utf8_lossy(&retry.stderr).contains("require review"),
        "{retry:?}"
    );
    assert!(!f.0.join("run-resume-resume").exists());
}

#[test]
fn trusted_check_rejects_incompatible_patch() {
    const CHECK: &str = "grep -Fq '\"user_id\"' login.json";
    for use_acceptance in [true, false] {
        let f = Fixture::new();
        let extra = if use_acceptance {
            format!("accept: {CHECK}\n")
        } else {
            String::new()
        };
        f.task(
            "backend",
            "",
            &extra,
            r#"
schema user_id 0
touch "$TEST_STATE/first"
wait_for web-accepted
wait_for mobile-accepted
contract show login-response | grep -F 'last agreed 1'
printf '{"userId":"42"}\n' > login.json
"#,
        );
        for consumer in ["web", "mobile"] {
            f.task(
                consumer,
                "",
                "",
                &format!(
                    r#"
wait_for first
contract accept login-response 1
touch "$TEST_STATE/{consumer}-accepted"
"#
                ),
            );
        }
        let extra = if use_acceptance {
            &[][..]
        } else {
            &[
                "--no-auto-merge",
                "--final-check",
                "grep -F '\"user_id\"' login.json || { echo 'login must return user_id'; exit 1; }",
            ][..]
        };
        let out = f.run("true", extra).output().unwrap();
        let results = f.results("run");
        assert!(!out.status.success(), "{out:?}\n{results}");
        assert_eq!(
            f.events("run")
                .iter()
                .filter(|(action, rev)| action == "accept" && *rev == 1)
                .count(),
            2
        );
        assert!(!results.contains("review_required"), "{results}");
        if use_acceptance {
            assert!(
                results
                    .lines()
                    .any(|line| line.starts_with("agent-1\ttests_failed\t")),
                "{out:?}\n{results}"
            );
            assert!(!f
                .git(&["cat-file", "-e", "integration/contracts:login.json"])
                .status
                .success());
        } else {
            assert!(
                results
                    .lines()
                    .any(|line| line.starts_with("agent-1\taccepted\t")),
                "{results}"
            );
            assert_eq!(
                fs::read_to_string(f.0.join("run/branch-final-check.log")).unwrap(),
                "login must return user_id\n"
            );
            assert!(!f
                .git(&["cat-file", "-e", "main:login.json"])
                .status
                .success());
        }
    }
}
