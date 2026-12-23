//! End-to-end tests of `swarm plan`, `swarm pr` and the `swarm run` flags they
//! sit beside, using the compiled binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

static NONCE: AtomicU64 = AtomicU64::new(1);

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "swarm-cli-{name}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("repo")).unwrap();
        let fixture = Self(root);
        let repo = fixture.0.join("repo");
        git(&repo, &["init", "--quiet"]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "base"]);
        fs::write(fixture.0.join("task-1.md"), "Update README.md\n").unwrap();
        fs::write(
            fixture.0.join("task-2.md"),
            "---\ndepends_on: [task-1]\n---\nExtend README.md\n",
        )
        .unwrap();
        fixture
    }

    fn swarm(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("swarm-home"))
            .args(args)
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) {
    let status = swarm_queue::process::git_command(repo)
        .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?}");
}

fn stdout(output: &Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[test]
fn plan_prints_text_and_json() {
    let fixture = Fixture::new("plan");
    let text = stdout(&fixture.swarm(&["plan", "repo", "task-1.md", "task-2.md"]));
    assert!(text.contains("task-1") && text.contains("task-2"), "{text}");

    let json = stdout(&fixture.swarm(&["plan", "repo", "task-1.md", "task-2.md", "--json"]));
    let json = json.trim();
    assert!(json.starts_with('{') && json.ends_with('}'), "{json}");
    assert!(json.contains("\"waves\""), "{json}");
}

#[test]
fn plan_without_accept_names_tasks_with_no_acceptance_check() {
    let fixture = Fixture::new("plan-without-accept");
    fs::write(
        fixture.0.join("gated.md"),
        "---\nname: gated\naccept: test -f README.md\n---\nExtend README.md\n",
    )
    .unwrap();
    fs::write(
        fixture.0.join("bare.md"),
        "---\nname: bare\n---\nUpdate README.md\n",
    )
    .unwrap();

    let text = stdout(&fixture.swarm(&["plan", "repo", "gated.md", "bare.md"]));
    assert!(
        text.contains("Tasks without an acceptance check\n  bare\n"),
        "{text}"
    );
    assert!(!text.contains("\n  gated\n"), "{text}");

    let json = stdout(&fixture.swarm(&["plan", "repo", "gated.md", "bare.md", "--json"]));
    assert!(
        json.contains("\"tasks_without_accept\":[\"bare\"]"),
        "{json}"
    );
}

#[test]
fn plan_command_runs_a_large_overlap_with_a_dependency() {
    let fixture = Fixture::new("plan-dependent-overlap");
    for n in 3..=5 {
        fs::write(fixture.0.join(format!("task-{n}.md")), "Update README.md\n").unwrap();
    }
    fs::write(
        fixture.0.join("task-2.md"),
        "---\ndepends_on: [agent-1]\n---\nExtend README.md\n",
    )
    .unwrap();
    let tests_path = "app with spaces/test_spec.py";
    let repo = fixture.0.join("repo");
    fs::create_dir_all(repo.join("app with spaces")).unwrap();
    fs::write(repo.join(tests_path), "").unwrap();
    git(&repo, &["add", "--", tests_path]);
    git(&repo, &["commit", "--quiet", "-m", "add tests"]);

    let plan = stdout(&fixture.swarm(&[
        "plan",
        "repo",
        "task-1.md",
        "task-2.md",
        "task-3.md",
        "task-4.md",
        "task-5.md",
    ]));
    let flags = plan
        .lines()
        .skip_while(|line| *line != "Suggested swarm run flags")
        .nth(1)
        .unwrap()
        .trim_start();
    assert!(
        flags.starts_with("--profile strict --land --gate-lanes 1"),
        "{plan}"
    );
    assert!(
        flags.contains("--protect 'app with spaces/test_spec.py'"),
        "{plan}"
    );

    let output = Command::new("sh")
        .current_dir(&fixture.0)
        .env("SWARM_HOME", fixture.0.join("swarm-home"))
        .args([
            "-c",
            &format!("\"$1\" run repo planned run true {flags} task-*.md -- true"),
            "sh",
            env!("CARGO_BIN_EXE_swarm"),
        ])
        .output()
        .unwrap();
    stdout(&output);
    assert!(fixture.0.join("run/summary.json").is_file());
}

#[test]
fn pr_reports_a_finished_run() {
    let fixture = Fixture::new("pr");
    stdout(&fixture.swarm(&[
        "run",
        "repo",
        "integrated",
        "run",
        "true",
        "--max-cost-usd=10",
        "--affected-tests",
        "--port-base",
        "21000",
        "--port-stride=5",
        "task-1.md",
        "task-2.md",
        "--",
        "sh",
        "-c",
        r#"echo "$SWARM_PORT_BASE" >> README.md
echo '{"type":"turn.completed","usage":{"input_tokens":200000,"cached_input_tokens":100000,"output_tokens":15000}}'"#,
        "runner",
        "-m",
        "gpt-6.1-terra",
    ]));

    // The model is only in the runner args. Budget checks, the saved total
    // and each PR row must all use the same rate for the two turns.
    assert!(!fixture.0.join("run/cost-cap-unenforced").exists());
    let printed = stdout(&fixture.swarm(&["pr", "run", "--title", "Wave two"]));
    assert!(printed.starts_with("Wave two\n"), "{printed}");
    assert!(printed.contains("agent-1"), "{printed}");
    assert!(
        printed.contains("| Total Cost (USD) | $0.2000 |"),
        "{printed}"
    );
    assert_eq!(printed.matches("$0.1000").count(), 2, "{printed}");

    stdout(&fixture.swarm(&["pr", "run", "--out=body.md", "--base", "main"]));
    let body = fs::read_to_string(fixture.0.join("body.md")).unwrap();
    assert!(body.contains("agent-2"), "{body}");
}

#[test]
fn run_and_pr_distinguish_acceptance_from_suite_failure() {
    let suite = "echo 'ACCEPTANCE CHECK FAILED for agent-1: private-output'; test ! -e bad";
    for (runner, repair, expected_log) in [
        ("echo changed >> README.md", false, Some("test.log")),
        ("true", false, Some("test.log")),
        ("touch bad", false, None),
        // The repair can change which check fails in either direction.
        (
            "if test -e bad; then mv bad other; else touch bad; fi",
            true,
            Some("test-after-repair.log"),
        ),
        (
            "if test -e other; then mv other bad; else touch other; fi",
            true,
            None,
        ),
    ] {
        let fixture = Fixture::new("acceptance");
        let check = format!("test -f '{}/missing'", fixture.0.display());
        fs::write(
            fixture.0.join("task-1.md"),
            format!("---\nname: readme-check\naccept: {check}\n---\nUpdate README.md\n"),
        )
        .unwrap();
        let mut args = vec!["run", "repo", "integrated", "run", suite];
        if repair {
            args.push("--repair");
        }
        args.extend(["task-1.md", "--", "sh", "-c", runner]);
        let run = fixture.swarm(&args);
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(1), "{stderr}");
        let results = fs::read_to_string(fixture.0.join("run/results.tsv")).unwrap();
        let row = results
            .lines()
            .find(|line| line.starts_with("agent-1\ttests_failed\t"))
            .unwrap_or_else(|| panic!("{results}"));
        assert_eq!(row.split('\t').count(), 10);
        assert!(String::from_utf8_lossy(&run.stdout).contains(row));
        let pr = stdout(&fixture.swarm(&["pr", "run"]));
        assert!(
            !pr.contains("private-output") && !pr.contains(fixture.0.to_string_lossy().as_ref()),
            "{pr}"
        );
        let failed = pr
            .lines()
            .find(|line| line.starts_with("| agent-1 | tests_failed |"))
            .unwrap_or_else(|| panic!("{pr}"));
        if let Some(log) = expected_log {
            let path = format!("agent-1/{log}");
            for expected in ["readme-check", "acceptance check failed", &check, &path] {
                assert!(stderr.contains(expected), "{stderr}");
            }
            assert!(failed.contains("Acceptance check failed"), "{failed}");
            assert!(results.contains("Acceptance check failed"), "{results}");
            let absolute = fixture.0.join("run").join(&path).canonicalize().unwrap();
            assert!(stderr.contains(&absolute.display().to_string()), "{stderr}");
            assert!(failed.contains(&path), "{failed}");
        } else {
            assert!(!stderr.contains("acceptance check failed"), "{stderr}");
            assert!(
                failed.contains("Test gate failed (see agent-1/"),
                "{failed}"
            );
            assert!(results.contains("Test gate failed"), "{results}");
        }
    }
}

#[test]
fn invalid_arguments_are_usage_errors() {
    let fixture = Fixture::new("usage");
    for args in [
        &["plan", "repo"][..],
        &["plan", "repo", "task-1.md", "--yaml"],
        &["pr", "run", "--title"],
        &["pr", "run", "--unknown"],
        &[
            "run",
            "repo",
            "b",
            "run",
            "true",
            "--max-cost-usd",
            "0",
            "task-1.md",
            "--",
            "true",
        ],
        &[
            "run",
            "repo",
            "b",
            "run",
            "true",
            "--max-cost-usd=inf",
            "task-1.md",
            "--",
            "true",
        ],
        &[
            "run",
            "repo",
            "b",
            "run",
            "true",
            "--port-base=0",
            "task-1.md",
            "--",
            "true",
        ],
        &[
            "run",
            "repo",
            "b",
            "run",
            "true",
            "--port-stride",
            "70000",
            "task-1.md",
            "--",
            "true",
        ],
    ] {
        assert_eq!(fixture.swarm(args).status.code(), Some(2), "{args:?}");
    }
}

#[test]
fn checked_plan_preserves_order_checks_and_external_edges() {
    let f = Fixture::new("group-checked");
    for (name, parent, path) in [
        ("a", "", "README.md"),
        ("b", "a", "README.md"),
        ("c", "b", "new.md"),
        ("d", "c", "README.md"),
    ] {
        fs::write(f.0.join(format!("{name}.md")),format!(
            "---\ndepends_on: [{parent}]\naccept: test -e {name} || exit 1\n---\nEdit {path} for {name}\n```python\nassert valid('example.toml')\n```\n"
        )).unwrap();
    }
    let args = [
        "plan",
        "repo",
        "a.md",
        "b.md",
        "c.md",
        "d.md",
        "--group-checked",
        "out",
        "--json",
    ];
    let plan = stdout(&f.swarm(&args));
    assert!(plan.contains(r#""members":["a","b"]"#), "{plan}");
    assert!(
        plan.contains(r#""members":["c"],"depends_on":["group-1"]"#),
        "{plan}"
    );
    assert!(
        plan.contains(r#""members":["d"],"depends_on":["group-2"]"#),
        "{plan}"
    );
    let body = fs::read_to_string(f.0.join("out/group-1.md")).unwrap();
    assert!(body.contains("sh -c 'test -e a || exit 1' && sh -c 'test -e b || exit 1'"));
    assert!(body.find("for a").unwrap() < body.find("for b").unwrap());
    assert!(!f.swarm(&args).status.success());
    assert_eq!(
        fs::read_to_string(f.0.join("out/group-1.md")).unwrap(),
        body
    );
}

#[test]
fn checked_plan_pairs_a_single_consumer_and_preserves_the_downstream_fork() {
    let f = Fixture::new("checked-pair");
    let repo = f.0.join("repo");
    for file in ["api.py", "parser.py", "cli.py", "gui.py"] {
        fs::write(repo.join(file), "pass\n").unwrap();
    }
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "modules"]);
    for (name, parent) in [
        ("api", "parser"),
        ("parser", ""),
        ("cli", "api"),
        ("gui", "api"),
    ] {
        fs::write(
            f.0.join(format!("{name}.md")),
            format!("---\ndepends_on: [{parent}]\naccept: grep -q done {name}.py\n---\nEdit {name}.py\n"),
        ).unwrap();
    }
    let plan = stdout(&f.swarm(&[
        "plan",
        "repo",
        "api.md",
        "cli.md",
        "gui.md",
        "parser.md",
        "--group-checked",
        "out",
        "--json",
    ]));
    assert!(
        plan.contains(r#""members":["parser","api"],"depends_on":[]"#),
        "{plan}"
    );
    assert_eq!(plan.matches(r#""depends_on":["group-1"]"#).count(), 2);
    let body = fs::read_to_string(f.0.join("out/group-1.md")).unwrap();
    assert!(body.contains("sh -c 'grep -q done parser.py' && sh -c 'grep -q done api.py'"));
    assert!(body.find("Edit parser.py").unwrap() < body.find("Edit api.py").unwrap());
}

#[test]
fn checked_batch_supplies_tracked_source_and_runs_all_member_checks() {
    let f = Fixture::new("checked-context");
    let repo = f.0.join("repo");
    fs::write(repo.join("items.py"), "def names():\n    return []\n").unwrap();
    fs::write(repo.join("ids.py"), "def ids():\n    return []\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "sources"]);
    for (name, file, symbol) in [
        ("one", "items.py", "names"),
        ("two", "items.py", "names"),
        ("three", "ids.py", "ids"),
        ("four", "ids.py", "ids"),
    ] {
        let task = format!(
            "---\naccept: grep -q {name} {file}\n---\nEdit {file} for {symbol}() to include {name}.\n"
        );
        fs::write(f.0.join(format!("{name}.md")), task).unwrap();
    }
    let plan = stdout(&f.swarm(&[
        "plan",
        "repo",
        "one.md",
        "two.md",
        "three.md",
        "four.md",
        "--group-checked",
        "out",
        "--json",
    ]));
    assert!(
        plan.contains(r#""members":["one","two","three","four"]"#),
        "{plan}"
    );
    let runner = r#"set -e
        prompt=$(cat)
        echo "$prompt" | grep -Fq '| def names():'
        echo "$prompt" | grep -Fq '| def ids():'
        echo '# one two' >> items.py
        echo '# three' >> ids.py"#;
    let run = f.swarm(&[
        "run",
        "repo",
        "review",
        "run",
        "true",
        "out/group-1.md",
        "--",
        "sh",
        "-c",
        runner,
    ]);
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    let rows = fs::read_to_string(f.0.join("run/results.tsv")).unwrap();
    assert!(rows.contains("agent-1\ttests_failed"), "{rows}");
    assert!(rows.contains("Acceptance check failed"), "{rows}");
}

#[test]
fn checked_plan_rejects_overrides_and_unchecked_work() {
    let f = Fixture::new("group-unsafe");
    for options in [
        "",
        "model: custom\naccept: true",
        "accept: true\nrunner: local",
        "accept: true\naccept_first: true",
    ] {
        fs::write(
            f.0.join("a.md"),
            format!("---\n{options}\n---\nEdit README.md"),
        )
        .unwrap();
        let output = f.swarm(&["plan", "repo", "a.md", "--group-checked", "out"]);
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("a.md"));
        assert!(!f.0.join("out").exists());
    }
}

#[test]
fn independent_checks_require_red_then_green_in_fresh_wrapped_trees() {
    let f = Fixture::new("independent");
    let repo = f.0.join("repo");
    fs::write(repo.join("README.md"), "fixed\n").unwrap();
    git(&repo, &["commit", "-qam", "candidate"]);
    for name in ["a", "b"] {
        fs::write(f.0.join(format!("{name}.md")),
        "---\naccept: test -f wrapped && test ! -e leak && touch leak && grep -q fixed README.md\n---\n").unwrap();
    }
    let args = [
        "verify",
        "repo",
        "HEAD^..HEAD",
        "--independent",
        "a.md",
        "--independent",
        "b.md",
        "--json",
        "--gate-wrapper",
        r#"sh -c 'touch wrapped && exec "$@"' wrapper"#,
    ];
    let report = stdout(&f.swarm(&args));
    assert_eq!(
        report.matches(r#""before":false,"after":true"#).count(),
        2,
        "{report}"
    );
    assert!(!repo.join("leak").exists());
    fs::write(f.0.join("a.md"), "---\naccept: true\n---\n").unwrap();
    let output = f.swarm(&args);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains(r#""before":true"#));
    fs::write(f.0.join("a.md"), "---\naccept: exit 2\n---\n").unwrap();
    let output = f.swarm(&args);
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("check a"));
}
