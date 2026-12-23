//! End-to-end tests of the DAG scheduler, per-worker environment isolation and
//! the cost cap, on real temporary Git repositories with shell runners.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use swarm_queue::{run_with_context, Run, RunContext, RunOptions};

static NONCE: AtomicU64 = AtomicU64::new(1);

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "swarm-wave2-{name}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("repo")).unwrap();
        let fixture = Self(root);
        let repo = fixture.repo();
        git(&repo, &["init", "--quiet"]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "base"]);
        fixture
    }

    fn repo(&self) -> PathBuf {
        self.0.join("repo")
    }

    fn run_dir(&self) -> PathBuf {
        self.0.join("run")
    }

    fn task(&self, name: &str, text: &str) -> String {
        let path = self.0.join(format!("{name}.md"));
        fs::write(&path, text).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn run(
        &self,
        tasks: &[String],
        script: &str,
        configure: impl FnOnce(&mut RunOptions<'_>),
    ) -> io::Result<bool> {
        self.run_gated(tasks, script, "true", configure)
    }

    fn run_gated(
        &self,
        tasks: &[String],
        script: &str,
        test: &str,
        configure: impl FnOnce(&mut RunOptions<'_>),
    ) -> io::Result<bool> {
        let (repo, directory) = (self.repo(), self.run_dir());
        let runner = ["sh".to_owned(), "-c".to_owned(), script.to_owned()];
        let mut options = RunOptions::from(Run {
            repo: &repo,
            branch: "integrated",
            directory: &directory,
            test,
            tasks,
            runner: &runner,
            union: false,
            repair: false,
            protect: None,
            land: false,
            timeout: Some(Duration::from_secs(60)),
            test_timeout: Some(Duration::from_secs(60)),
            jobs: None,
            cold_gate: false,
        });
        configure(&mut options);
        run_with_context(options, &RunContext::isolated(true))
    }

    fn show(&self, file: &str) -> String {
        git(&self.repo(), &["show", &format!("integrated:{file}")])
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.run_dir().join(file)).unwrap()
    }

    /// The outcome column of one agent's row in `results.tsv`.
    fn outcome(&self, agent: &str) -> String {
        let results = self.read("results.tsv");
        results
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{agent}\t")))
            .and_then(|rest| rest.split('\t').next())
            .unwrap_or_else(|| panic!("no row for {agent}:\n{results}"))
            .to_owned()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = swarm_queue::process::git_command(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

const DAG_RUNNER: &str = r#"set -e
prompt=$(cat)
case "$prompt" in
  *MAKE_SCHEMA*) sleep 1; echo schema-v1 > schema.txt ;;
  *MAKE_IMPL*) sed 's/^/impl-of-/' schema.txt > impl.txt ;;
esac
"#;

fn dag_tasks(fixture: &Fixture, first: &str) -> Vec<String> {
    vec![
        fixture.task("task-1", first),
        fixture.task("task-2", "---\ndepends_on: [task-1]\n---\nMAKE_IMPL\n"),
    ]
}

#[test]
fn dependent_task_starts_from_the_landed_work_of_its_dependency() {
    for land in [false, true] {
        let fixture = Fixture::new("dag");
        let tasks = dag_tasks(&fixture, "MAKE_SCHEMA\n");
        // With `land`, the runner exits without calling `.swarm/land`, so the
        // queue integrates its checkout when it finishes.
        let green = fixture
            .run(&tasks, DAG_RUNNER, |options| options.land = land)
            .unwrap();
        assert!(green, "{}", fixture.read("results.tsv"));
        assert_eq!(fixture.show("schema.txt"), "schema-v1");
        assert_eq!(fixture.show("impl.txt"), "impl-of-schema-v1");
    }
}

#[test]
fn failed_dependency_blocks_downstream_tasks_without_spawning_them() {
    let fixture = Fixture::new("cascade");
    let mut tasks = dag_tasks(&fixture, "FAIL\n");
    tasks.push(fixture.task("task-3", "---\ndepends_on: [task-2]\n---\nMAKE_IMPL\n"));
    let green = fixture
        .run(&tasks, "grep -q FAIL && exit 1; exit 0", |options| {
            options.jobs = Some(1)
        })
        .unwrap();
    assert!(!green);
    assert_eq!(fixture.outcome("agent-1"), "worker_failed");
    for agent in ["agent-2", "agent-3"] {
        assert_eq!(fixture.outcome(agent), "dependency_failed");
        assert!(!fixture.run_dir().join(agent).join("agent.log").exists());
    }
    let events = fixture.read("events.jsonl");
    assert!(events.contains("dependency_failed"), "{events}");
}

#[test]
fn dependency_cycle_is_invalid_input() {
    let fixture = Fixture::new("cycle");
    let tasks = vec![
        fixture.task("task-1", "---\ndepends_on: [task-2]\n---\none\n"),
        fixture.task("task-2", "---\ndepends_on: [task-1]\n---\ntwo\n"),
    ];
    let error = fixture.run(&tasks, "true", |_| {}).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn every_worker_gets_its_own_ports_and_database() {
    let fixture = Fixture::new("env");
    let tasks: Vec<String> = (1..=3)
        .map(|n| fixture.task(&format!("task-{n}"), "work\n"))
        .collect();
    let script = r#"echo "$SWARM_WORKER_INDEX:$SWARM_PORT_BASE:$SWARM_TEST_DB" > "env-$SWARM_WORKER_ID.txt""#;
    let gate_log = fixture.0.join("gates.txt");
    let gate = format!(
        "echo \"$SWARM_WORKER_ID $SWARM_PORT_BASE\" >> '{}'",
        gate_log.display()
    );
    let green = fixture
        .run_gated(&tasks, script, &gate, |options| {
            options.port_base = Some(20000);
            options.port_stride = 10;
        })
        .unwrap();
    assert!(green, "{}", fixture.read("results.tsv"));
    for (n, port) in [(1, 20000), (2, 20010), (3, 20020)] {
        assert_eq!(
            fixture.show(&format!("env-agent-{n}.txt")),
            format!("{n}:{port}:swarm_test_{n}")
        );
    }
    // Gates use a range after the last worker's.
    let gates = fs::read_to_string(gate_log).unwrap();
    assert!(!gates.is_empty());
    for line in gates.lines() {
        assert!(
            line.starts_with("gate-") && line.ends_with(" 20030"),
            "{line}"
        );
    }
}

#[test]
fn cost_over_the_cap_stops_the_run() {
    let fixture = Fixture::new("budget");
    let tasks = dag_tasks(&fixture, "SPEND\n");
    let started = Instant::now();
    let green = fixture
        .run(
            &tasks,
            r#"echo '{"total_cost_usd": 5.0}'; sleep 30"#,
            |options| options.max_cost_usd = Some(1.0),
        )
        .unwrap();
    assert!(!green);
    assert!(started.elapsed() < Duration::from_secs(25));
    assert_eq!(fixture.outcome("agent-1"), "budget_exceeded");
    assert_eq!(fixture.outcome("agent-2"), "budget_exceeded");
    assert!(fixture
        .read("summary.json")
        .contains("\"budget_exceeded\": true"));
}

#[test]
fn cost_under_the_cap_does_not_stop_the_run() {
    let fixture = Fixture::new("under-budget");
    let tasks = vec![fixture.task("task-1", "work\n")];
    let green = fixture
        .run(
            &tasks,
            r#"echo '{"total_cost_usd": 0.5}'; echo done > out.txt"#,
            |options| options.max_cost_usd = Some(1.0),
        )
        .unwrap();
    assert!(green, "{}", fixture.read("results.tsv"));
    assert!(fixture
        .read("summary.json")
        .contains("\"budget_exceeded\": false"));
}
