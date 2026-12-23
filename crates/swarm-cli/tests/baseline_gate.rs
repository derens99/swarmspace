//! When the baseline test run happens, and when an earlier verdict stands in
//! for it.
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use swarm_queue::process::git_command;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "swarm-baseline-gate-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root.canonicalize().unwrap());
        let repo = fixture.0.join("repo");
        fs::create_dir(&repo).unwrap();
        fixture.git(&["init", "-q", "-b", "main"]);
        fs::write(repo.join("base.txt"), "base\n").unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "base"]);
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let output = git_command(&self.0.join("repo"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn path(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap_or_default()
    }

    /// One task, run by `runner`, into `<name>` on branch `integration/<name>`.
    fn run(&self, name: &str, gate: &str, flags: &[&str], runner: &str) -> Output {
        let task = self.0.join(format!("{name}.md"));
        fs::write(&task, format!("---\nname: {name}\n---\nAdd {name}.txt.")).unwrap();
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .args(["run", "repo", &format!("integration/{name}"), name, gate])
            .args(["--train", "--no-auto-merge", "--jobs", "2"])
            .args(["--no-slots", "--no-broker", "--no-governor"])
            .args(["--gate-cache-dir", "cache", "--test-timeout", "30"])
            .args(flags)
            .arg(task)
            .args(["--", "sh", "-c", runner])
            .output()
            .unwrap()
    }
}

/// A gate that passes on the base only once an agent has started: the base
/// has no `landed.txt`, and the agent leaves a marker outside its checkout
/// before it does anything else.
fn gate_waiting_for_an_agent(f: &Fixture, polls: u32) -> String {
    format!(
        r#"test -f landed.txt && exit 0
i=0
while ! test -f '{marker}'; do
    i=$((i + 1))
    test "$i" -lt {polls} || {{ echo 'no agent started during the baseline'; exit 1; }}
    sleep 0.05
done"#,
        marker = f.path("agent-started"),
    )
}

fn agent_leaving_a_marker(f: &Fixture) -> String {
    format!(
        "touch '{}'\ncat >/dev/null\necho landed > landed.txt",
        f.path("agent-started")
    )
}

#[test]
fn eager_workers_start_while_the_baseline_test_is_running() {
    let f = Fixture::new("eager");
    let out = f.run(
        "eager",
        &gate_waiting_for_an_agent(&f, 1200),
        &["--eager-workers"],
        &agent_leaving_a_marker(&f),
    );
    let report = f.read("eager/results.tsv");
    assert_eq!(out.status.code(), Some(0), "{out:?}\n{report}");
    let base = report.find("# base\t").expect("a base line");
    let landed = report.find("agent-1\taccepted\t").expect("an accepted row");
    assert!(base < landed, "{report}");
    assert!(report.contains("status=true"), "{report}");
    assert_eq!(f.git(&["show", "integration/eager:landed.txt"]), "landed\n");
}

#[test]
fn without_eager_workers_no_agent_starts_before_the_baseline_passes() {
    let f = Fixture::new("ordered");
    let out = f.run(
        "ordered",
        &gate_waiting_for_an_agent(&f, 10),
        &[],
        &agent_leaving_a_marker(&f),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("baseline failed"), "{stderr}");
    assert!(!f.0.join("agent-started").exists());
}

#[test]
fn a_failing_baseline_stops_eager_workers_and_publishes_nothing() {
    let f = Fixture::new("red");
    let started = Instant::now();
    // The agent would run for a minute; the base fails once it has started.
    let gate = format!(
        "while ! test -f '{}'; do sleep 0.05; done\nexit 1",
        f.path("agent-started")
    );
    let runner = format!(
        "touch '{}'\ncat >/dev/null\nsleep 60\necho late > late.txt",
        f.path("agent-started")
    );
    let out = f.run("red", &gate, &["--eager-workers"], &runner);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(started.elapsed() < Duration::from_secs(45), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("baseline failed"), "{stderr}");
    assert!(stderr.contains("Eager workers were stopped"), "{stderr}");
    assert!(!stderr.contains("before any task ran"), "{stderr}");
    assert!(f.read("red/results.tsv").contains("status=false"));
    let retry = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .current_dir(&f.0)
        .env("SWARM_HOME", f.0.join("home"))
        .args(["resume", "red"])
        .output()
        .unwrap();
    assert!(!retry.status.success());
    assert!(
        String::from_utf8_lossy(&retry.stderr).contains("red/base.log"),
        "{retry:?}"
    );
    // The base never passed, so not even the base is published as verified.
    assert_eq!(f.git(&["branch", "--list", "integration/red"]), "");
}

#[test]
fn eager_workers_wait_for_the_baseline_when_their_checkouts_are_seeded_from_it() {
    let f = Fixture::new("warm");
    let out = f.run(
        "warm",
        &gate_waiting_for_an_agent(&f, 10),
        &["--eager-workers", "--warm-workers"],
        &agent_leaving_a_marker(&f),
    );
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--eager-workers has no effect with --warm-workers"),
        "{stderr}"
    );
    assert!(!f.0.join("agent-started").exists());
}

#[test]
fn a_run_based_on_a_landed_tree_takes_its_baseline_from_that_landing() {
    let f = Fixture::new("carried");
    let gate = format!("echo run >> '{}'", f.path("gate-runs"));
    let runner = |name: &str| format!("cat >/dev/null\necho {name} > {name}.txt");

    let out = f.run("first", &gate, &[], &runner("first"));
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    // The base, then the train that landed the task.
    assert_eq!(f.read("gate-runs"), "run\nrun\n");
    assert!(!f.read("first/base.log").contains("gate cache hit"));

    // What the first run verified becomes the base of the second.
    f.git(&["reset", "-q", "--hard", "integration/first"]);
    let out = f.run(
        "second",
        &gate,
        &["--reuse-landed-baseline"],
        &runner("second"),
    );
    let report = f.read("second/results.tsv");
    assert_eq!(out.status.code(), Some(0), "{out:?}\n{report}");
    assert!(
        f.read("second/base.log").contains("gate cache hit: passed"),
        "{}",
        f.read("second/base.log")
    );
    assert!(report.contains("agent-1\taccepted\t"), "{report}");
    // Only the second run's own train ran the command again.
    assert_eq!(f.read("gate-runs"), "run\nrun\nrun\n");
}

#[test]
fn default_cache_keeps_baseline_only_checks_separate_from_train_checks() {
    let f = Fixture::new("tier-sensitive");
    let gate = r#"test "$SWARM_TIER" != baseline || test ! -f first.txt"#;
    let out = f.run("first", gate, &[], "cat >/dev/null; echo first > first.txt");
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    f.git(&["reset", "-q", "--hard", "integration/first"]);
    let out = f.run("second", gate, &[], &agent_leaving_a_marker(&f));
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stderr).contains("baseline failed"));
    assert!(!f.0.join("agent-started").exists());
    assert_eq!(f.git(&["branch", "--list", "integration/second"]), "");
}
