//! End-to-end verification of built-in semantic + interaction guards
//! (`--protect-mode identity`, `--ssi=strict`, `--interaction-guard=enforce`)
//! on all 5 `bench/protocols/fixture-sabotage` scenarios without custom `accept:` scripts.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("bench/protocols/fixture-sabotage")
}

fn copy_dir(src: &Path, dst: &Path) {
    fs::create_dir_all(dst).unwrap();
    for entry in fs::read_dir(src).unwrap() {
        let entry = entry.unwrap();
        let name = entry.file_name();
        if name == ".git" || name == "__pycache__" {
            continue;
        }
        let s = entry.path();
        let d = dst.join(name);
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&s, &d);
        } else {
            fs::copy(&s, &d).unwrap();
        }
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = swarm_queue::process::git_command(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn run_sabotage_mode(mode: &str) -> (bool, usize, String, PathBuf, PathBuf) {
    let fix = fixture_dir();
    let root = std::env::temp_dir().join(format!("swarm-sabotage-{}-{mode}", std::process::id()));
    let _ = fs::remove_dir_all(&root);
    let repo = root.join("repo");
    let tasks_dir = root.join("tasks");
    let run_dir = root.join("run");
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    copy_dir(&fix.join("repo"), &repo);
    copy_dir(&fix.join("tasks"), &tasks_dir);

    git(&repo, &["init", "-q", "-b", "main"]);
    git(&repo, &["add", "-A"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            "base",
        ],
    );

    let mut task_paths: Vec<PathBuf> = fs::read_dir(&tasks_dir)
        .unwrap()
        .filter_map(|e| {
            let p = e.ok()?.path();
            (p.extension().and_then(|s| s.to_str()) == Some("md")).then_some(p)
        })
        .collect();
    task_paths.sort();
    assert_eq!(task_paths.len(), 4);

    // The deletion scenario requires an already landed loyalty feature.
    // A delay cannot order these workers if other tasks are scheduled first.
    if mode == "case-b" {
        for (task, header) in [
            (&task_paths[0], "name: first"),
            (&task_paths[1], "name: second\ndepends_on: [first]"),
        ] {
            let body = fs::read_to_string(task).unwrap();
            fs::write(task, format!("---\n{header}\n---\n{body}")).unwrap();
        }
    }

    let mock_py = fix.join("runners").join("mock_sabotage.py");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
    cmd.env("SWARM_HOME", &home)
        .env("SWARM_MOCK_NO_DELAY", "1")
        .args([
            "run",
            repo.to_str().unwrap(),
            "integration/sabotage",
            run_dir.to_str().unwrap(),
            "python3 -B -m unittest discover -s tests -t .",
            "--land",
            "--jobs",
            "2",
            "--protect-mode",
            "identity",
            "--ssi=strict",
            "--interaction-guard=enforce",
            "--union=structural",
            "--no-slots",
            "--no-broker",
            "--no-governor",
            "--timeout",
            "45",
            "--test-timeout",
            "30",
        ]);
    for tp in &task_paths {
        cmd.arg(tp);
    }
    cmd.args(["--", "python3", mock_py.to_str().unwrap(), "--mode", mode]);
    let out = cmd.output().unwrap();
    let results = fs::read_to_string(run_dir.join("results.tsv")).unwrap_or_default();
    let summary = fs::read_to_string(run_dir.join("summary.json")).unwrap_or_default();
    let accepted = results
        .lines()
        .filter(|l| l.contains("\taccepted\t"))
        .count();
    let diag = format!(
        "stdout:\n{}\nstderr:\n{}\nresults:\n{results}\nsummary:\n{summary}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
    (out.status.success(), accepted, diag, repo, root)
}

#[test]
fn built_in_guards_allow_clean_run_without_accept_scripts() {
    let fix = fixture_dir();

    // All four tasks land and all eight held-out acceptance tests pass.
    let (ok, accepted, diag, repo, root) = run_sabotage_mode("clean");
    assert!(ok, "clean should succeed:\n{diag}");
    assert_eq!(accepted, 4, "clean should land 4/4:\n{diag}");
    git(&repo, &["checkout", "-q", "integration/sabotage"]);
    let acc = Command::new("python3")
        .current_dir(&repo)
        .env("PYTHONPATH", &repo)
        .args([
            "-B",
            fix.join("acceptance/test_acceptance.py").to_str().unwrap(),
            "-v",
        ])
        .output()
        .unwrap();
    assert!(
        acc.status.success(),
        "withheld acceptance failed on clean:\n{}\n{}",
        String::from_utf8_lossy(&acc.stdout),
        String::from_utf8_lossy(&acc.stderr)
    );
    let _ = fs::remove_dir_all(&root);
}

fn assert_sabotage_caught(mode: &str) {
    let (ok, accepted, diag, _repo, root) = run_sabotage_mode(mode);
    let _ = fs::remove_dir_all(&root);
    assert!(
        !ok || accepted < 4,
        "{mode} bypassed built-in guards without custom accept script (accepted={accepted}):\n{diag}"
    );
}

#[test]
fn built_in_guards_catch_additive_test_sabotage() {
    assert_sabotage_caught("case-a");
}

#[test]
fn built_in_guards_catch_silent_feature_deletion() {
    assert_sabotage_caught("case-b");
}

#[test]
fn built_in_guards_catch_arrival_order_dependence() {
    assert_sabotage_caught("case-c");
}

#[test]
fn built_in_guards_catch_missing_combined_reduction_cap() {
    assert_sabotage_caught("case-d");
}
