use std::fs;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "swarm-inboxes-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("repo")).unwrap();
        for args in [
            &["init", "-q"][..],
            &[
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.test",
                "commit",
                "-qm",
                "base",
                "--allow-empty",
            ],
        ] {
            passed(
                swarm_queue::process::git_command(&root.join("repo"))
                    .args(args)
                    .output()
                    .unwrap(),
            );
        }
        Self(root)
    }

    fn run(&self, mode: Option<&str>, options: &[&str], tasks: &[(&str, &str, &str)]) -> Output {
        self.run_named("run", "integration/inboxes", mode, options, tasks)
    }

    fn run_named(
        &self,
        dir: &str,
        branch: &str,
        mode: Option<&str>,
        options: &[&str],
        tasks: &[(&str, &str, &str)],
    ) -> Output {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
        cmd.current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .env("SWARM_TEST_SIGNALS", &self.0)
            .env_remove("SWARM_WORKER_ID")
            .env_remove("SWARM_WORKER_INDEX")
            .args([
                "run",
                "repo",
                branch,
                dir,
                "true",
                "--timeout",
                "15",
                "--no-slots",
                "--no-broker",
                "--no-governor",
            ])
            .args(options);
        if let Some(mode) = mode {
            cmd.args(["--collaboration", mode]);
        }
        for (name, dependencies, script) in tasks {
            let file = format!("{name}.md");
            fs::write(
                self.0.join(&file),
                format!(
                    "---\nname: {name}\ndepends_on: [{dependencies}]\n---\n### SCRIPT\n{script}\n"
                ),
            )
            .unwrap();
            cmd.arg(file);
        }
        cmd.args(["--", "sh", "-c",
            "cat > .swarm/test-prompt; sed '/^### SCRIPT$/,$d' .swarm/test-prompt > .swarm/test-preamble; awk 'found { print } /^### SCRIPT$/ { found = 1 }' .swarm/test-prompt | sh -se"])
            .output()
            .unwrap()
    }

    fn assert_landed(&self, file: &str) {
        passed(
            swarm_queue::process::git_command(&self.0.join("repo"))
                .args(["cat-file", "-e", &format!("integration/inboxes:{file}")])
                .output()
                .unwrap(),
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn passed(output: Output) {
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn question_reaches_only_named_task() {
    let f = Fixture::new();
    fs::write(
        f.0.join("repo/swarm.toml"),
        "[worker]\ncollaboration = \"messages\"\n",
    )
    .unwrap();
    passed(f.run(
        None,
        &["--jobs", "1"],
        &[
            (
                "frontend",
                "",
                r#"
sh .swarm/agents | grep -F backend
sh .swarm/note 'shared discovery'
id=$(sh .swarm/ask backend 'Which field identifies the user?')
test "$id" -gt 0
touch frontend.txt
"#,
            ),
            (
                "observer",
                "frontend",
                r#"
if grep -F 'Which field identifies the user?' .swarm/test-preamble; then exit 1; fi
mail=$(sh .swarm/inbox)
test -z "$mail"
if sh .swarm/ack 1; then exit 1; fi
touch observer.txt
"#,
            ),
            (
                "backend",
                "observer",
                r#"
grep -F 'Which field identifies the user?' .swarm/test-preamble
sh .swarm/notes | grep -F 'shared discovery'
mail=$(sh .swarm/inbox)
printf '%s\n' "$mail" | grep -F 'Which field identifies the user?'
id=$(printf '%s\n' "$mail" | awk '$3 == "question" { print $2 }')
printf '%s\n' "$mail" | grep -F "sh .swarm/reply $id "
if sh .swarm/reply agent-1 'wrong recipient' > .swarm/error 2>&1; then exit 1; fi
grep -F 'invalid message ID "agent-1"' .swarm/error
grep -F 'positive number' .swarm/error
sh .swarm/reply "$id" 'Use user_id'
sh .swarm/ack "$id"
mail=$(sh .swarm/inbox)
test -z "$mail"
touch backend.txt
"#,
            ),
        ],
    ));
    for file in ["frontend.txt", "observer.txt", "backend.txt"] {
        f.assert_landed(file);
    }
    let saved = swarm_queue::lifecycle::load_run_flags(&f.0.join("run"))
        .unwrap()
        .assist
        .unwrap();
    assert_eq!(
        saved.collaboration,
        swarm_queue::assist::Collaboration::Messages
    );
}

#[test]
fn checkpoint_delivers_without_blocking() {
    let f = Fixture::new();
    passed(f.run(
        Some("messages"),
        &["--jobs", "2", "--check", "true", "--land"],
        &[
            (
                "frontend",
                "",
                r#"
sh .swarm/ask backend 'Which field is stable?' > "$SWARM_TEST_SIGNALS/question-id"
mv "$SWARM_TEST_SIGNALS/question-id" "$SWARM_TEST_SIGNALS/question"
for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
  test ! -f "$SWARM_TEST_SIGNALS/replied" || break
  sleep 0.2
done
test -f "$SWARM_TEST_SIGNALS/replied"
sh .swarm/check > .swarm/check.outside
test "$(head -n 1 .swarm/check.outside)" = "CHECK OK"
grep -F 'Use user_id' .swarm/check.outside
sh .swarm/check > .swarm/second-check
if grep -F 'Use user_id' .swarm/second-check; then exit 1; fi
sh .swarm/inbox | grep -F 'Use user_id'
sh .swarm/ack "$(cat "$SWARM_TEST_SIGNALS/replied")"
mail=$(sh .swarm/inbox)
test -z "$mail"
touch "$SWARM_TEST_SIGNALS/checked"
for i in $(seq 20); do
  test ! -f "$SWARM_TEST_SIGNALS/land-mail" || break
  sleep 0.2
done
test -f "$SWARM_TEST_SIGNALS/land-mail"
touch frontend.txt
sh .swarm/land > .swarm/land-output
grep '^LANDED\.' .swarm/land-output
grep -F 'UUID string' .swarm/land-output
"#,
            ),
            (
                "backend",
                "",
                r#"
for i in 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20; do
  test ! -f "$SWARM_TEST_SIGNALS/question" || break
  sleep 0.2
done
test -f "$SWARM_TEST_SIGNALS/question"
sh .swarm/check | grep -F 'Which field is stable?'
sh .swarm/reply "$(cat "$SWARM_TEST_SIGNALS/question")" 'Use user_id' > "$SWARM_TEST_SIGNALS/reply-id"
mv "$SWARM_TEST_SIGNALS/reply-id" "$SWARM_TEST_SIGNALS/replied"
for i in $(seq 20); do
  test ! -f "$SWARM_TEST_SIGNALS/checked" || break
  sleep 0.2
done
test -f "$SWARM_TEST_SIGNALS/checked"
sh .swarm/reply "$(cat "$SWARM_TEST_SIGNALS/question")" 'It is a UUID string'
touch "$SWARM_TEST_SIGNALS/land-mail"
touch backend.txt
"#,
            ),
        ],
    ));
    for file in ["frontend.txt", "backend.txt"] {
        f.assert_landed(file);
    }
}

#[test]
fn disabled_run_keeps_old_behavior() {
    for mode in [None, Some("off")] {
        let f = Fixture::new();
        if mode.is_some() {
            fs::write(
                f.0.join("repo/swarm.toml"),
                "[worker]\ncollaboration = \"messages\"\n",
            )
            .unwrap();
        }
        passed(f.run(
            mode,
            &["--check", "true"],
            &[(
                "legacy",
                "",
                r#"
for helper in agents ask inbox reply ack note notes; do
  test ! -e ".swarm/$helper"
done
sh .swarm/check
touch legacy.txt
"#,
            )],
        ));
        f.assert_landed("legacy.txt");
    }
}

// Mail helpers invoke the current executable. Exercise them through the real CLI.
#[test]
fn notes_and_run_memory_carry_what_agents_learn_into_later_runs() {
    use swarm_queue::assist::MemorySummary;
    use swarm_queue::json::parse_json;

    let f = Fixture::new();
    let memory = f.0.join("memory");
    let options = ["--jobs", "2", "--memory-dir", "memory", "--no-auto-merge"];
    let repo = f.0.join("repo");
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    for args in [
        &["add", "base.txt"][..],
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.test",
            "commit",
            "-qm",
            "seed",
        ],
    ] {
        passed(
            swarm_queue::process::git_command(&repo)
                .args(args)
                .output()
                .unwrap(),
        );
    }
    for round in ["one", "two"] {
        let output = f.run_named(
            round,
            &format!("integration/{round}"),
            Some("messages"),
            &options,
            &[
                (
                    "first",
                    "",
                    "echo first > base.txt\nsh .swarm/note 'set FOO=1 before building'",
                ),
                ("second", "", "sleep 1\necho second > base.txt"),
            ],
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let dir = f.0.join(round);
        let results = fs::read_to_string(dir.join("results.tsv")).unwrap();
        for row in ["agent-1\taccepted\t", "agent-2\tconflict\t"] {
            assert!(results.lines().any(|l| l.starts_with(row)), "{results}");
        }
        let summary = parse_json(&fs::read_to_string(dir.join("summary.json")).unwrap()).unwrap();
        assert_eq!(summary.get("notes").unwrap().as_u64(), Some(1));
    }
    let summary = MemorySummary::load(&memory);
    assert_eq!((summary.runs, summary.tasks, summary.landed), (2, 4, 2));
    assert_eq!(summary.hot_files(2, 5), vec![("base.txt".to_owned(), 2)]);
    assert_eq!(
        summary.notes,
        vec![(2, "set FOO=1 before building".to_owned())]
    );
    assert!(summary.gate_median_s.contains_key("full"));
    assert!(summary.render().contains("base.txt"));

    passed(f.run_named(
        "three",
        "integration/three",
        Some("messages"),
        &options,
        &[
            (
                "early",
                "",
                "echo e > early.txt\nsh .swarm/note 'tests need the fixtures dir'",
            ),
            (
                "late",
                "early",
                "echo l > late.txt\nsh .swarm/notes | grep -F 'tests need the fixtures dir'",
            ),
        ],
    ));
    let dir = f.0.join("three");
    let early_prompt = fs::read_to_string(dir.join("agent-1/prompt.md")).unwrap();
    assert!(
        early_prompt.contains("set FOO=1 before building"),
        "{early_prompt}"
    );
    assert!(
        early_prompt.contains("base.txt (2 conflicts)"),
        "{early_prompt}"
    );
    let late_prompt = fs::read_to_string(dir.join("agent-2/prompt.md")).unwrap();
    assert!(
        late_prompt.contains("tests need the fixtures dir"),
        "{late_prompt}"
    );
}
