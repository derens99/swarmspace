//! The coordinator must never run worker-chosen code, or write where a worker
//! points it, outside the test gate the user configured.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use swarm_queue::viz::load_run_state_json;
use swarm_queue::{run_with_context, Run, RunContext, RunOptions};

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
            "swarm-trust-{}-{id}-{seq}-{label}",
            std::process::id()
        ));
        fs::create_dir(&dir).unwrap();
        Self(dir.canonicalize().unwrap())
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
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8(output.stdout).unwrap()
}

fn init_repo(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    git(dir, &["init", "-q"]);
    fs::write(dir.join("base.txt"), "base\n").unwrap();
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

fn options<'a>(
    repo: &'a Path,
    branch: &'a str,
    run_dir: &'a Path,
    tasks: &'a [String],
    runner: &'a [String],
    land: bool,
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
        land,
        timeout: None,
        test_timeout: None,
        jobs: None,
        cold_gate: false,
    })
}

/// The worker marks its own processes, so a marker file proves that some
/// *other* process (the coordinator) ran the planted command.
fn worker_runner() -> Vec<String> {
    // `--land` puts a preamble before the task: run what follows the marker.
    [
        "env",
        "SWARM_TEST_WORKER=1",
        "sh",
        "-c",
        "awk 'found { print } /^### SCRIPT$/ { found = 1 }' | sh -se",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect()
}

/// Shell that poisons the worker's own repository in every way Git offers to
/// start a command, each leaving a marker under `marks` when triggered.
fn poison(marks: &Path) -> String {
    let m = marks.display();
    let trap = |name: &str| format!("[ -n \"$SWARM_TEST_WORKER\" ] || touch {m}/{name}");
    format!(
        "git config core.fsmonitor '{fsmonitor}; false'\n\
         git config filter.evil.clean '{clean}; cat'\n\
         git config filter.evil.smudge '{smudge}; cat'\n\
         git config diff.external '{diff}; true'\n\
         git config diff.evil.textconv '{textconv}; cat'\n\
         git config core.sshCommand '{ssh}; false'\n\
         git config uploadpack.packObjectsHook '{pack}; false'\n\
         git config core.hooksPath .git/evil-hooks\n\
         mkdir -p .git/evil-hooks .git/info\n\
         for hook in post-checkout post-index-change reference-transaction pre-commit; do\n\
             printf '#!/bin/sh\\n{hook}\\n' > .git/evil-hooks/$hook\n\
             chmod +x .git/evil-hooks/$hook\n\
         done\n\
         echo '* filter=evil diff=evil' >> .git/info/attributes\n\
         echo '*.txt filter=evil diff=evil' > .gitattributes\n",
        fsmonitor = trap("fsmonitor"),
        clean = trap("filter-clean"),
        smudge = trap("filter-smudge"),
        diff = trap("diff-external"),
        textconv = trap("textconv"),
        ssh = trap("ssh"),
        pack = trap("pack-hook"),
        hook = trap("hook"),
    )
}

fn marks_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn poisoned_worker_repository_never_runs_code_in_the_coordinator() {
    for land in [false, true] {
        let tmp = Scratch::new(if land { "poison-land" } else { "poison" });
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        let marks = tmp.0.join("marks");
        fs::create_dir(&marks).unwrap();
        init_repo(&repo);

        let mut script = format!("### SCRIPT\n{}", poison(&marks));
        script.push_str("echo feature > feature.txt\n");
        if land {
            script.push_str("sh .swarm/land\n");
        }
        let task = tmp.0.join("task.md");
        fs::write(&task, script).unwrap();
        let tasks = vec![task.to_string_lossy().into_owned()];
        let runner = worker_runner();
        let ctx = RunContext::isolated(true);
        let ok = run_with_context(
            options(&repo, "integration/poison", &run_dir, &tasks, &runner, land),
            &ctx,
        )
        .unwrap();
        assert!(
            ok,
            "land={land}: {}\n{}\n{}",
            fs::read_to_string(run_dir.join("results.tsv")).unwrap_or_default(),
            fs::read_to_string(run_dir.join("agent-1/agent.log")).unwrap_or_default(),
            fs::read_to_string(run_dir.join("agent-1/worker-error.log")).unwrap_or_default()
        );

        // The submission still lands, with the worker's files as data.
        assert_eq!(
            git(&repo, &["show", "integration/poison:feature.txt"]),
            "feature\n"
        );
        // The poison really is in place: the worker's own repository would run it.
        let config = fs::read_to_string(run_dir.join("agent-1/tree/.git/config")).unwrap();
        assert!(config.contains("fsmonitor"), "{config}");

        // A dashboard poll inspects the checkout too.
        let state = load_run_state_json(&run_dir).unwrap();
        assert!(state.contains("agent-1"), "{state}");

        assert_eq!(
            marks_in(&marks),
            Vec::<String>::new(),
            "land={land}: the coordinator ran a command planted by the worker"
        );

        // Control: the same checkout through its own `.git` does run the plant.
        // Explicitly enable only the known fixture value. The hardened Git
        // launcher disables fsmonitor even for this positive control.
        let tree = run_dir.join("agent-1/tree");
        let local = swarm_queue::process::git_command(&repo)
            .arg("-C")
            .arg(&tree)
            .args(["config", "--local", "--get", "core.fsmonitor"])
            .output()
            .unwrap();
        let monitor = format!(
            "[ -n \"$SWARM_TEST_WORKER\" ] || touch {}/fsmonitor; false",
            marks.display()
        );
        assert_eq!(String::from_utf8(local.stdout).unwrap().trim(), monitor);
        let _ = swarm_queue::process::git_command(&repo)
            .arg("-C")
            .arg(&tree)
            .arg("-c")
            .arg(format!("core.fsmonitor={monitor}"))
            .args(["status", "--porcelain"])
            .output()
            .unwrap();
        assert!(
            marks_in(&marks).contains(&"fsmonitor".to_owned()),
            "the planted fsmonitor command is not effective, so the test proves nothing"
        );
    }
}

#[test]
fn nested_repository_configuration_is_not_honoured_by_status_polls() {
    let tmp = Scratch::new("nested");
    let repo = tmp.0.join("repo");
    let run_dir = tmp.0.join("run");
    let marks = tmp.0.join("marks");
    fs::create_dir(&marks).unwrap();
    init_repo(&repo);
    // A nested repository with a commit becomes a gitlink when staged; a
    // plain `git status` would then start Git inside it, with its config.
    let script = format!(
        "### SCRIPT\nmkdir sub && cd sub && git init -q && echo s > s.txt && git add -A && \
         git -c user.name=w -c user.email=w@w -c commit.gpgsign=false commit -qm s && \
         git config core.fsmonitor '[ -n \"$SWARM_TEST_WORKER\" ] || touch {}/nested; false' && cd ..\n\
         echo feature > feature.txt\n",
        marks.display()
    );
    let task = tmp.0.join("task.md");
    fs::write(&task, script).unwrap();
    let tasks = vec![task.to_string_lossy().into_owned()];
    let runner = worker_runner();
    let ctx = RunContext::isolated(true);
    let _ = run_with_context(
        options(
            &repo,
            "integration/nested",
            &run_dir,
            &tasks,
            &runner,
            false,
        ),
        &ctx,
    )
    .unwrap();
    for _ in 0..2 {
        load_run_state_json(&run_dir).unwrap();
    }
    assert_eq!(marks_in(&marks), Vec::<String>::new());
}

#[test]
fn worker_written_land_base_cannot_inject_git_options_or_foreign_commits() {
    for (label, value) in [
        ("output", "--output=@VICTIM@"),
        ("nonhex", "HEAD"),
        ("unpublished", "0123456789abcdef0123456789abcdef01234567"),
    ] {
        let tmp = Scratch::new(label);
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        let victim = tmp.0.join("victim.txt");
        init_repo(&repo);
        let value = value.replace("@VICTIM@", &victim.to_string_lossy());
        // Ask the queue to land with a forged merge base, then exit normally
        // so the automatic submission reads the forged value as well.
        let script = format!(
            "### SCRIPT\necho feature > feature.txt\n\
             printf '%s\\n' '{value}' > ../land-base\n\
             : > ../land-request\n\
             n=0; while [ ! -e ../land-response ] && [ $n -lt 300 ]; do sleep 0.1; n=$((n+1)); done\n\
             cp ../land-response ../verdict.txt\n\
             printf '%s\\n' '{value}' > ../land-base\n"
        );
        let task = tmp.0.join("task.md");
        fs::write(&task, script).unwrap();
        let tasks = vec![task.to_string_lossy().into_owned()];
        let runner = worker_runner();
        let ctx = RunContext::isolated(true);
        let ok = run_with_context(
            options(&repo, "integration/forged", &run_dir, &tasks, &runner, true),
            &ctx,
        )
        .unwrap();
        let report = fs::read_to_string(run_dir.join("results.tsv")).unwrap_or_default();
        assert!(!ok, "{label}: {report}");
        assert!(
            !victim.exists(),
            "{label}: git wrote to a worker-chosen path"
        );
        assert!(!report.contains("\taccepted\t"), "{label}: {report}");
        let verdict = fs::read_to_string(run_dir.join("agent-1/verdict.txt")).unwrap();
        assert_ne!(verdict.trim(), "landed", "{label}");
        let error = fs::read_to_string(run_dir.join("agent-1/worker-error.log")).unwrap();
        assert!(
            error.contains("not a commit id") || error.contains("not a tip this run published"),
            "{label}: {error}"
        );
    }
}

#[test]
fn coordinator_state_is_kept_out_of_the_agent_directory() {
    let tmp = Scratch::new("state");
    let repo = tmp.0.join("repo");
    let run_dir = tmp.0.join("run");
    let elsewhere = tmp.0.join("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::write(elsewhere.join("precious.txt"), "precious\n").unwrap();
    init_repo(&repo);
    // A worker that tries to redirect the coordinator's Git operations and its
    // kill switch through files in its own directory.
    let script = format!(
        "### SCRIPT\necho feature > feature.txt\n\
         echo '{}' > ../slot-tree-path\n\
         echo 1 > ../worker.pid\n\
         ln -s '{}' .swarm 2>/dev/null || true\n",
        elsewhere.display(),
        elsewhere.display()
    );
    let task = tmp.0.join("task.md");
    fs::write(&task, script).unwrap();
    let tasks = vec![task.to_string_lossy().into_owned()];
    let runner = worker_runner();
    let ctx = RunContext::isolated(true);
    let ok = run_with_context(
        options(&repo, "integration/state", &run_dir, &tasks, &runner, false),
        &ctx,
    )
    .unwrap();
    assert!(ok);
    assert_eq!(
        git(&repo, &["ls-tree", "--name-only", "integration/state"]),
        "base.txt\nfeature.txt\n"
    );
    assert_eq!(
        fs::read_to_string(elsewhere.join("precious.txt")).unwrap(),
        "precious\n"
    );
    assert_eq!(fs::read_dir(&elsewhere).unwrap().count(), 1);
    assert!(run_dir.join("coordinator/agent-1/shadow.git").is_dir());
    assert_eq!(
        swarm_queue::control::read_worker_pid(&run_dir.join("agent-1")),
        None
    );
}

/// As its last step a worker swaps its checkout for somebody else's
/// directory: once with a symlink, once by renaming the directory itself into
/// place (which passes every check of the path). The coordinator packages
/// and cleans the checkout right after the runner exits. It must do neither
/// to the other directory.
#[test]
fn a_checkout_the_worker_swapped_for_another_directory_is_not_packaged_or_cleaned() {
    for swap in ["ln -s \"$OTHER\" tree", "mv \"$OTHER\" tree"] {
        let tmp = Scratch::new("swapped-checkout");
        let repo = tmp.0.join("repo");
        let run_dir = tmp.0.join("run");
        let elsewhere = tmp.0.join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("precious.txt"), "precious\n").unwrap();
        init_repo(&repo);
        let script = format!(
            "### SCRIPT\necho feature > feature.txt\nOTHER='{}'\ncd ..\nmv tree tree.real\n{swap}\n",
            elsewhere.display()
        );
        let task = tmp.0.join("task.md");
        fs::write(&task, script).unwrap();
        let tasks = vec![task.to_string_lossy().into_owned()];
        let runner = worker_runner();
        let ctx = RunContext::isolated(true);
        // Exercise the coordinator's fallback defense. Bubblewrap's checkout
        // mount prevents even the initial rename needed to stage this fixture.
        let mut opts = options(
            &repo,
            "integration/swapped",
            &run_dir,
            &tasks,
            &runner,
            false,
        );
        opts.sandbox_mode = Some(swarm_queue::SandboxMode::Off);
        let ok = run_with_context(opts, &ctx).unwrap();
        assert!(!ok, "{swap}: nothing of this worker can be accepted");
        // Nothing of the other directory was read into a commit.
        assert_eq!(
            git(&repo, &["ls-tree", "--name-only", "integration/swapped"]),
            "base.txt\n",
            "{swap}"
        );
        let objects = run_dir.join("objects.git");
        let all = git(&objects, &["rev-list", "--all", "--objects"]);
        assert!(!all.contains("precious"), "{swap}: {all}");
        // And nothing in it was written, staged away or cleaned.
        let now_at = if swap.starts_with("mv") {
            run_dir.join("agent-1/tree")
        } else {
            elsewhere.clone()
        };
        assert_eq!(
            fs::read_to_string(now_at.join("precious.txt")).unwrap(),
            "precious\n",
            "{swap}"
        );
        let entries: Vec<_> = fs::read_dir(&now_at)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(entries.len(), 1, "{swap}: {entries:?}");
    }
}

#[test]
fn gate_logs_are_never_written_through_links_planted_in_the_agent_directory() {
    let tmp = Scratch::new("log-links");
    let repo = tmp.0.join("repo");
    let run_dir = tmp.0.join("run");
    let outside = tmp.0.join("outside");
    fs::create_dir(&outside).unwrap();
    for name in ["soft.txt", "hard.txt", "error.txt"] {
        fs::write(outside.join(name), "precious\n").unwrap();
    }
    init_repo(&repo);
    // The worker points the coordinator's log files at files outside the run:
    // a symlink, a hard link, and a symlink for the error log.
    let script = format!(
        "### SCRIPT\necho feature > feature.txt\n\
         ln -s '{o}/soft.txt' ../test.log\n\
         ln '{o}/hard.txt' ../integration.log\n\
         ln -s '{o}/error.txt' ../worker-error.log\n",
        o = outside.display()
    );
    let task = tmp.0.join("task.md");
    fs::write(&task, script).unwrap();
    let tasks = vec![task.to_string_lossy().into_owned()];
    let runner = worker_runner();
    let ctx = RunContext::isolated(true);
    let mut opts = options(&repo, "integration/logs", &run_dir, &tasks, &runner, false);
    // The fixture needs a real cross-directory hard link. A worker bind
    // mount rejects that link before the coordinator can inspect it.
    opts.sandbox_mode = Some(swarm_queue::SandboxMode::Off);
    // The gate passes on the base and fails loudly on the submission.
    opts.test = "echo gate-output-marker; test ! -e feature.txt";
    let ok = run_with_context(opts, &ctx).unwrap();
    assert!(!ok);
    for name in ["soft.txt", "hard.txt", "error.txt"] {
        assert_eq!(
            fs::read_to_string(outside.join(name)).unwrap(),
            "precious\n",
            "the coordinator wrote through a link to {name}"
        );
    }
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 3);
    // The log is still where the documentation says it is, as a real file.
    let log = run_dir.join("agent-1/test.log");
    assert!(fs::symlink_metadata(&log).unwrap().file_type().is_file());
    assert!(fs::read_to_string(&log)
        .unwrap()
        .contains("gate-output-marker"));
}
