#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use swarm_queue::{run_with_context, Run, RunContext, RunOptions, UnionMode};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "swarm-qtest-{}-{id}-{seq}-{label}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = swarm_queue::process::git_command(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed: {}\n{}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr),
        String::from_utf8_lossy(&output.stdout),
    );
    String::from_utf8(output.stdout).unwrap()
}

fn init_repo(dir: &Path, files: &[(&str, &str)]) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    for (name, content) in files {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, content).unwrap();
    }
    git(dir, &["add", "."]);
    git(
        dir,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-qm",
            "base",
        ],
    );
}

fn write_tasks(dir: &Path, tasks: &[&str]) -> Vec<String> {
    tasks
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let p = dir.join(format!("task-{i}.md"));
            fs::write(&p, text).unwrap();
            p.to_string_lossy().into_owned()
        })
        .collect()
}

fn default_opts<'a>(
    repo: &'a Path,
    branch: &'a str,
    run_dir: &'a Path,
    test: &'a str,
    tasks: &'a [String],
    runner: &'a [String],
) -> RunOptions<'a> {
    RunOptions::from(Run {
        repo,
        branch,
        directory: run_dir,
        test,
        tasks,
        runner,
        union: false,
        repair: false,
        protect: None,
        land: false,
        timeout: None,
        test_timeout: None,
        jobs: None,
        cold_gate: false,
    })
}

#[test]
fn bug1_sync_worker_preserves_warm_ignored_cache_unless_cold() {
    let runner_script = r#"input=$(cat)
case "$input" in
*"You are the integrator"*)
    if test -f cache/warm.marker; then echo warm > ../repair-cache.txt; else echo cold > ../repair-cache.txt; fi
    printf 'one\ntwo\n' > shared.txt
    ;;
*) eval "$input" ;;
esac"#;
    let runner = vec!["sh".to_owned(), "-c".to_owned(), runner_script.to_owned()];
    let tasks_text = [
        "echo one > shared.txt",
        "sleep 1; mkdir -p cache; echo ok > cache/warm.marker; echo two > shared.txt",
    ];
    let files = [("shared.txt", "base\n"), (".gitignore", "cache/\n")];

    for (cold_gate, expected) in [(false, "warm\n"), (true, "cold\n")] {
        let tmp = Scratch::new(if cold_gate { "cold" } else { "warm" });
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        init_repo(&repo, &files);
        let tasks = write_tasks(&tmp.0, &tasks_text);
        let mut opts = default_opts(
            &repo,
            "integration/cache",
            &run_dir,
            "true",
            &tasks,
            &runner,
        );
        opts.repair = true;
        opts.cold_gate = cold_gate;
        let ctx = RunContext::isolated(!cold_gate);
        let ok = run_with_context(opts, &ctx).unwrap();
        assert!(ok, "cold_gate={cold_gate}");
        let observed = fs::read_to_string(run_dir.join("agent-2/repair-cache.txt")).unwrap();
        assert_eq!(observed, expected, "cold_gate={cold_gate}");
    }
}

#[test]
fn bug3_land_timeout_does_not_stall_behind_another_workers_gate() {
    let tmp = Scratch::new("landtimeout");
    let repo = tmp.0.join("repo");
    let run_dir = tmp.0.join("run");
    init_repo(&repo, &[("base.txt", "base\n")]);
    let runner_script = r#"sed -n '/^# Your task$/,$p' | sed 1d | sh -se"#;
    let runner = vec!["sh".to_owned(), "-c".to_owned(), runner_script.to_owned()];
    // Agent 1 holds the integration gate for 6s.
    // Agent 2 calls `.swarm/land` while Agent 1's gate is running; Agent 2's
    // 2s timeout must fire instead of stalling on blocking `verdict.recv()`.
    let tasks = write_tasks(
        &tmp.0,
        &[
            "echo slow > slow.txt; sh .swarm/land",
            "sleep 1; echo fast > fast.txt; sh .swarm/land",
        ],
    );
    let gate = "if test -f slow.txt && test ! -f fast.txt; then sleep 6; fi";
    let mut opts = default_opts(&repo, "integration/to", &run_dir, gate, &tasks, &runner);
    opts.land = true;
    opts.timeout = Some(Duration::from_secs(2));
    let ctx = RunContext::isolated(true);
    let started = Instant::now();
    let ok = run_with_context(opts, &ctx).unwrap();
    assert!(!ok);
    let report = fs::read_to_string(run_dir.join("results.tsv")).unwrap();
    assert!(report.contains("agent-2\tworker_failed\t"), "{report}");
    let err_log = fs::read_to_string(run_dir.join("agent-2/worker-error.log")).unwrap();
    assert!(err_log.contains("killed"), "{err_log}");
    // Total wall time is bounded by Agent 1's 6s gate, and Agent 2 timed out promptly.
    assert!(started.elapsed() < Duration::from_secs(15));
}

#[test]
fn bug5_isolated_object_store_prevents_source_repo_pollution() {
    let tmp = Scratch::new("isoobj");
    let repo = tmp.0.join("repo");
    let run_dir = tmp.0.join("run");
    init_repo(&repo, &[("base.txt", "base\n")]);
    let sentinel = "REJECTED_UNIQUE_SENTINEL_9876543210";
    let tasks = write_tasks(
        &tmp.0,
        &[
            "echo good > good.txt",
            &format!("echo {sentinel} > broken.txt"),
        ],
    );
    let runner = vec!["sh".to_owned(), "-se".to_owned()];
    let opts = default_opts(
        &repo,
        "integration/iso",
        &run_dir,
        "test ! -e broken.txt",
        &tasks,
        &runner,
    );
    let ctx = RunContext::isolated(true);
    let ok = run_with_context(opts, &ctx).unwrap();
    assert!(!ok);
    assert!(run_dir.join("objects.git").is_dir());
    assert!(!run_dir.join("integration").exists());

    // Landed file is published on the integration branch.
    assert_eq!(git(&repo, &["show", "integration/iso:good.txt"]), "good\n");

    // Rejected submission commit MUST NOT exist in the source repository's object store!
    // Submissions are packaged in the coordinator's own Git directory for the
    // worker, never in the worker's repository.
    let rejected_commit = git(
        &run_dir.join("coordinator/agent-2/shadow.git"),
        &["rev-parse", "refs/swarm/submission"],
    );
    let rejected_commit = rejected_commit.trim();
    let in_source = swarm_queue::process::git_command(&repo)
        .args(["cat-file", "-e", rejected_commit])
        .status()
        .unwrap();
    assert!(
        !in_source.success(),
        "rejected commit {rejected_commit} leaked into source repo .git/objects!"
    );
}

#[test]
fn feature1_append_only_unions_appends_and_preserves_diff3_on_rewrites() {
    let runner = vec!["sh".to_owned(), "-se".to_owned()];

    // 1. Pure append-append succeeds under AppendOnly.
    {
        let tmp = Scratch::new("ao-append");
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        init_repo(&repo, &[("list.txt", "base\n")]);
        let tasks = write_tasks(
            &tmp.0,
            &["echo one >> list.txt", "sleep 1; echo two >> list.txt"],
        );
        let mut opts = default_opts(&repo, "integration/ao1", &run_dir, "true", &tasks, &runner);
        opts.union_mode = UnionMode::AppendOnly;
        let ctx = RunContext::isolated(true);
        assert!(run_with_context(opts, &ctx).unwrap());
        assert_eq!(
            git(&repo, &["show", "integration/ao1:list.txt"]),
            "base\none\ntwo\n"
        );
    }

    // 2. In-place rewrite conflict is NOT blindly concatenated under AppendOnly;
    //    without repair it is rejected as conflict, and with repair the agent
    //    sees clean 3-way diff3 conflict markers including the base line.
    {
        let tmp = Scratch::new("ao-rewrite-reject");
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        init_repo(&repo, &[("code.txt", "val = 0\n")]);
        let tasks = write_tasks(
            &tmp.0,
            &[
                "echo 'val = 1' > code.txt",
                "sleep 1; echo 'val = 2' > code.txt",
            ],
        );
        let mut opts = default_opts(&repo, "integration/ao2", &run_dir, "true", &tasks, &runner);
        opts.union_mode = UnionMode::AppendOnly;
        let ctx = RunContext::isolated(true);
        assert!(!run_with_context(opts, &ctx).unwrap());
        let report = fs::read_to_string(run_dir.join("results.tsv")).unwrap();
        assert!(report.contains("agent-2\tconflict\t"), "{report}");
        let conflicted_tree = fs::read_to_string(run_dir.join("agent-2/tree/code.txt")).unwrap();
        assert!(conflicted_tree.contains("<<<<<<<"), "{conflicted_tree}");
        assert!(conflicted_tree.contains("|||||||"), "{conflicted_tree}");
        assert!(conflicted_tree.contains("val = 0"), "{conflicted_tree}");
        assert!(conflicted_tree.contains("======="), "{conflicted_tree}");
        assert!(conflicted_tree.contains(">>>>>>>"), "{conflicted_tree}");
    }

    // 3. `--land` + `UnionMode::AppendOnly`: append auto-unions, rewrite leaves diff3 markers.
    {
        let tmp = Scratch::new("ao-land");
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        init_repo(&repo, &[("list.txt", "base\n"), ("code.txt", "val = 0\n")]);
        let land_runner = vec![
            "sh".to_owned(),
            "-c".to_owned(),
            r#"sed -n '/^# Your task$/,$p' | sed 1d | sh -se"#.to_owned(),
        ];
        // All three edits must start on the original tree, and the rewrite
        // must conflict with the first landing. Time-based ordering can let
        // the rewrite win when checkout or gate work stalls.
        let markers = swarm_core::util::sh_quote(tmp.0.to_str().unwrap());
        let script = |body: &str| {
            format!(
                "root={markers}\nwait_for() {{ while [ ! -f \"$root/$1\" ]; do sleep 0.05; done; }}\n{body}"
            )
        };
        let tasks = write_tasks(
            &tmp.0,
            &[
                &script(
                    r#"echo one >> list.txt; echo 'val = 1' > code.txt
                       wait_for append; wait_for rewrite
                       sh .swarm/land && touch "$root/first""#,
                ),
                &script(
                    r#"echo two >> list.txt; touch "$root/append"
                       wait_for first; sh .swarm/land && touch "$root/second""#,
                ),
                &script(
                    r#"echo 'val = 2' > code.txt; touch "$root/rewrite"
                       wait_for second; sh .swarm/land && exit 1
                       grep -q '^||||||| ' code.txt || exit 1
                       grep -q 'val = 0' code.txt || exit 1
                       echo 'val = 3' > code.txt; sh .swarm/land"#,
                ),
            ],
        );
        let mut opts = default_opts(
            &repo,
            "integration/ao-land",
            &run_dir,
            "true",
            &tasks,
            &land_runner,
        );
        opts.jobs = Some(3);
        opts.timeout = Some(Duration::from_secs(30));
        opts.land = true;
        opts.union_mode = UnionMode::AppendOnly;
        let ctx = RunContext::isolated(true);
        assert!(run_with_context(opts, &ctx).unwrap());
        assert_eq!(
            git(&repo, &["show", "integration/ao-land:list.txt"]),
            "base\none\ntwo\n"
        );
        assert_eq!(
            git(&repo, &["show", "integration/ao-land:code.txt"]),
            "val = 3\n"
        );
    }
}

#[test]
fn feature3_trailers_and_causal_peer_delta_brief_in_repair_and_land() {
    // Part 1: Repair prompt gets peer-delta brief + landed commits have Swarm trailers.
    {
        let tmp = Scratch::new("intent-repair");
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        init_repo(
            &repo,
            &[(
                "orders.py",
                "def order_total(items) -> int:\n    return 1\n",
            )],
        );
        let runner_script = r#"input=$(cat)
case "$input" in
*"You are the integrator"*)
    printf 'class Totals:\n    pass\ndef order_total(items) -> Totals:\n    return Totals()\n# merged\n' > orders.py
    ;;
*) sed -n '/^# cmd$/,$p' <<EOF | sed 1d | sh -se
$input
EOF
    ;;
esac"#;
        let runner = vec!["sh".to_owned(), "-c".to_owned(), runner_script.to_owned()];
        let tasks = write_tasks(
            &tmp.0,
            &[
                "# Return structured Totals from order_total\n# cmd\nprintf 'class Totals:\\n    pass\\ndef order_total(items) -> Totals:\\n    return Totals()\\n' > orders.py",
                "# Add logging to order_total\n# cmd\nsleep 1; printf 'def order_total(items) -> int:\\n    return 2\\n' > orders.py",
            ],
        );
        let mut opts = default_opts(
            &repo,
            "integration/intent",
            &run_dir,
            "true",
            &tasks,
            &runner,
        );
        opts.repair = true;
        let ctx = RunContext::isolated(true);
        assert!(run_with_context(opts, &ctx).unwrap());

        // Check commit trailers on landed branch.
        let log_body = git(&repo, &["log", "--format=%B", "HEAD..integration/intent"]);
        assert!(log_body.contains("Swarm-Task: agent-1"), "{log_body}");
        assert!(
            log_body.contains("Swarm-Intent: Return structured Totals from order_total"),
            "{log_body}"
        );
        assert!(
            log_body.contains("Swarm-Changes: mutated=order_total(->Totals)"),
            "{log_body}"
        );

        // Check peer-delta brief injected into agent-2/repair.md.
        let repair_md = fs::read_to_string(run_dir.join("agent-2/repair.md")).unwrap();
        assert!(
            repair_md.contains("# Relevant peer changes since your base"),
            "{repair_md}"
        );
        assert!(
            repair_md.contains("Return structured Totals from order_total"),
            "{repair_md}"
        );
        assert!(
            repair_md.contains("mutated=order_total(->Totals)"),
            "{repair_md}"
        );
    }

    // Part 2: `.swarm/land` conflict output prints `# Relevant peer changes since your base`.
    {
        let tmp = Scratch::new("intent-land");
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        init_repo(
            &repo,
            &[(
                "orders.py",
                "def order_total(items) -> int:\n    return 1\n",
            )],
        );
        let runner_script = r#"sed -n '/^# cmd$/,$p' | sed 1d | sh -se"#;
        let runner = vec!["sh".to_owned(), "-c".to_owned(), runner_script.to_owned()];
        let tasks = write_tasks(
            &tmp.0,
            &[
                "# Return structured Totals from order_total\n# cmd\nprintf 'class Totals:\\n    pass\\ndef order_total(items) -> Totals:\\n    return Totals()\\n' > orders.py; sh .swarm/land",
                "# Update order_total\n# cmd\nsleep 2; printf 'def order_total(items) -> int:\\n    return 2\\n' > orders.py; sh .swarm/land > ../land-out.txt && exit 1; printf 'class Totals:\\n    pass\\ndef order_total(items) -> Totals:\\n    return Totals()\\n' > orders.py; sh .swarm/land",
            ],
        );
        let mut opts = default_opts(
            &repo,
            "integration/land-intent",
            &run_dir,
            "true",
            &tasks,
            &runner,
        );
        opts.land = true;
        let ctx = RunContext::isolated(true);
        assert!(run_with_context(opts, &ctx).unwrap());
        let land_out = fs::read_to_string(run_dir.join("agent-2/land-out.txt")).unwrap();
        assert!(
            land_out.contains("# Relevant peer changes since your base"),
            "{land_out}"
        );
        assert!(
            land_out.contains("Return structured Totals from order_total"),
            "{land_out}"
        );
    }
}
