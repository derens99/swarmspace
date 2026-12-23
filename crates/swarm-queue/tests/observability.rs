//! Integration coverage for the run event stream.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use swarm_queue::viz::render_viz_html;
use swarm_queue::{run_with_options, Run, RunOptions};

static COUNTER: AtomicU64 = AtomicU64::new(0);

const BILLING: &str = "\
def coupon(total):
    return total


# padding keeps the two edits in separate hunks
# .
# .
# .
# .
# .


def loyalty(total):
    return total
";

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "swarm-obs-test-{}-{id}-{seq}-{label}",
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

fn git(repo: &Path, args: &[&str]) {
    let output = swarm_queue::process::git_command(repo)
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    fs::write(dir.join("billing.py"), BILLING).unwrap();
    fs::write(dir.join(".gitignore"), "__pycache__/\n").unwrap();
    git(dir, &["add", "."]);
    git(dir, &["commit", "-qm", "base"]);
}

fn write_tasks(dir: &Path, tasks: &[String]) -> Vec<String> {
    tasks
        .iter()
        .enumerate()
        .map(|(i, text)| {
            let path = dir.join(format!("task-{i}.md"));
            fs::write(&path, text).unwrap();
            path.to_string_lossy().into_owned()
        })
        .collect()
}

fn options<'a>(
    repo: &'a Path,
    branch: &'a str,
    run_dir: &'a Path,
    tasks: &'a [String],
    runner: &'a [String],
) -> RunOptions<'a> {
    RunOptions::from(Run {
        repo,
        branch,
        directory: run_dir,
        test: "true",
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

/// A runner that executes the task text below the `--land` preamble as shell.
fn land_task_runner() -> Vec<String> {
    vec![
        "sh".to_owned(),
        "-c".to_owned(),
        r#"sed -n '/^# Your task$/,$p' | sed 1d | sh -se"#.to_owned(),
    ]
}

#[test]
fn land_run_writes_event_stream_and_renders_both_agents() {
    let tmp = Scratch::new("events");
    let repo = tmp.0.join("repo");
    let run_dir = tmp.0.join("run");
    init_repo(&repo);
    let tasks = write_tasks(
        &tmp.0,
        &[
            "echo one > one.txt; sh .swarm/land".to_owned(),
            "echo two > two.txt; sh .swarm/land".to_owned(),
        ],
    );
    let runner = land_task_runner();
    let mut opts = options(&repo, "integration/events", &run_dir, &tasks, &runner);
    opts.land = true;
    assert!(run_with_options(opts).unwrap());

    let events = fs::read_to_string(run_dir.join("events.jsonl")).unwrap();
    for line in events.lines() {
        assert!(line.starts_with('{') && line.ends_with('}'), "{line}");
    }
    let of_kind = |kind: &str| -> Vec<&str> {
        let needle = format!("\"event\":\"{kind}\"");
        events.lines().filter(|l| l.contains(&needle)).collect()
    };

    let start = of_kind("run_start");
    assert_eq!(start.len(), 1, "{events}");
    assert!(
        start[0].contains("\"branch\":\"integration/events\""),
        "{events}"
    );

    let finished = of_kind("run_finished");
    assert_eq!(finished.len(), 1, "{events}");
    assert!(
        finished[0].contains("\"branch\":\"integration/events\""),
        "{events}"
    );

    let phases = of_kind("worker_phase");
    let landed = of_kind("block_landed");
    assert_eq!(landed.len(), 2, "{events}");
    for agent in ["agent-1", "agent-2"] {
        let needle = format!("\"agent\":\"{agent}\"");
        assert!(start[0].contains(&needle), "{events}");
        assert!(phases.iter().any(|l| l.contains(&needle)), "{events}");
        assert!(landed.iter().any(|l| l.contains(&needle)), "{events}");
    }

    let html = render_viz_html(&run_dir, None).unwrap();
    assert!(html.contains("</html>"));
    assert!(html.contains("agent-1"));
    assert!(html.contains("agent-2"));
}
