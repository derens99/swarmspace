//! `swarm run` and `swarm resume` do not guess at, or silently drop, what they
//! were given: a script path is a test command, a task file is not, flags that
//! could have no effect are refused, and `--flag=value` works everywhere.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use swarm_queue::lifecycle::load_run_manifest;

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        let id = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("swarm-{}-{id}-{label}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }

    /// `swarm`, started in the repository, with its own `SWARM_HOME`.
    fn swarm(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_swarm"))
            .current_dir(self.0.join("repo"))
            .env("SWARM_HOME", self.0.join("home"))
            .args(args)
            .output()
            .unwrap()
    }

    fn git(&self, args: &[&str]) {
        let status = swarm_queue::process::git_command(&self.0.join("repo"))
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "{args:?}");
    }

    /// A repository holding `files`, and a one-line task file beside it whose
    /// text the `sh` runner executes.
    fn repo(&self, files: &[(&str, &str, u32)], task: &str) {
        let repo = self.0.join("repo");
        fs::create_dir(&repo).unwrap();
        self.git(&["init", "--quiet", "-b", "main"]);
        self.git(&["config", "user.name", "Test"]);
        self.git(&["config", "user.email", "test@localhost"]);
        self.git(&["config", "commit.gpgsign", "false"]);
        fs::write(repo.join("a.txt"), "hi\n").unwrap();
        for (name, text, mode) in files {
            fs::write(repo.join(name), text).unwrap();
            fs::set_permissions(repo.join(name), fs::Permissions::from_mode(*mode)).unwrap();
        }
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "-m", "base"]);
        fs::write(self.0.join("task.md"), task).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const CONFIG: &str = "[gate]\nfull_cmd = \"test -f a.txt\"\n[slots]\ndisk_floor_gb = 0\n";

/// Flags that keep a configured run's caches out of the developer's `~/.swarm`.
fn isolated(tmp: &Scratch) -> Vec<String> {
    vec![
        "--no-slots".to_owned(),
        "--no-broker".to_owned(),
        "--no-governor".to_owned(),
        "--gate-cache-dir".to_owned(),
        tmp.0.join("gate-cache").display().to_string(),
        "--memory-dir".to_owned(),
        tmp.0.join("memory").display().to_string(),
    ]
}

fn usage_error(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn a_script_path_is_the_test_command_even_with_a_configured_one() {
    let tmp = Scratch::new("script-test");
    tmp.repo(
        &[
            ("swarm.toml", CONFIG, 0o644),
            ("verify.sh", "#!/bin/sh\ntest -f a.txt\n", 0o755),
        ],
        "echo ok > b.txt\n",
    );
    let flags = isolated(&tmp);
    let mut args = vec!["run", ".", "work", "../run", "./verify.sh"];
    args.extend(flags.iter().map(String::as_str));
    args.extend(["../task.md", "--", "sh"]);
    let out = tmp.swarm(&args);
    assert!(out.status.success(), "{out:?}");
    let manifest = load_run_manifest(&tmp.0.join("run")).unwrap();
    assert_eq!(manifest.test, "./verify.sh");
    assert_eq!(manifest.tasks.len(), 1, "{:?}", manifest.tasks);
}

#[test]
fn a_task_file_is_still_a_task_when_the_test_command_is_configured() {
    let tmp = Scratch::new("configured");
    tmp.repo(&[("swarm.toml", CONFIG, 0o644)], "echo ok > b.txt\n");
    let flags = isolated(&tmp);
    let mut args = vec!["run", ".", "work", "../run", "../task.md"];
    args.extend(flags.iter().map(String::as_str));
    args.extend(["--", "sh"]);
    let out = tmp.swarm(&args);
    assert!(out.status.success(), "{out:?}");
    let manifest = load_run_manifest(&tmp.0.join("run")).unwrap();
    assert_eq!(manifest.test, "test -f a.txt");
    assert_eq!(manifest.tasks.len(), 1, "{:?}", manifest.tasks);
}

#[test]
fn a_forgotten_test_command_is_reported_instead_of_running_a_task_file() {
    let tmp = Scratch::new("forgotten");
    tmp.repo(&[], "echo ok > b.txt\n");
    let out = tmp.swarm(&[
        "run",
        ".",
        "work",
        "../run",
        "../task.md",
        "../task.md",
        "--",
        "sh",
    ]);
    let stderr = usage_error(&out);
    assert!(
        stderr.contains("missing <test-command>: '../task.md' looks like a task file"),
        "{stderr}"
    );
    assert!(!tmp.0.join("run").exists());
}

#[test]
fn the_test_command_can_be_given_as_an_option() {
    let tmp = Scratch::new("test-flag");
    tmp.repo(&[], "echo ok > b.txt\n");
    let out = tmp.swarm(&[
        "run",
        ".",
        "work",
        "../run",
        "../task.md",
        "--test=test -f a.txt",
        "--",
        "sh",
    ]);
    assert!(out.status.success(), "{out:?}");
    let manifest = load_run_manifest(&tmp.0.join("run")).unwrap();
    assert_eq!(manifest.test, "test -f a.txt");
    assert_eq!(manifest.tasks.len(), 1, "{:?}", manifest.tasks);
}

#[test]
fn protect_mode_without_a_pathspec_is_refused() {
    let tmp = Scratch::new("protect-mode");
    tmp.repo(&[], "echo ok > b.txt\n");
    for mode in ["lines", "semantic", "strict"] {
        let out = tmp.swarm(&[
            "run",
            ".",
            "work",
            "../run",
            "true",
            "--protect-mode",
            mode,
            "../task.md",
            "--",
            "sh",
        ]);
        let stderr = usage_error(&out);
        assert!(
            stderr.contains(&format!(
                "--protect-mode {mode} needs --protect <pathspec> (or --profile safe|strict|proof)"
            )),
            "{stderr}"
        );
    }
    assert!(!tmp.0.join("run").exists());
    // A profile that supplies the pathspec is enough: the run gets as far as
    // its baseline, which this test command fails.
    let out = tmp.swarm(&[
        "run",
        ".",
        "work",
        "../run",
        "false",
        "--profile",
        "safe",
        "--protect-mode",
        "strict",
        "../task.md",
        "--",
        "sh",
    ]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(stderr.contains("baseline failed"), "{stderr}");
    // The profile's default pathspec matches nothing here, and says so.
    assert!(
        stderr.contains("protects the pathspec 'tests', which matches no tracked file"),
        "{stderr}"
    );
}

#[test]
fn post_merge_without_a_merge_is_refused_by_run_and_resume() {
    let tmp = Scratch::new("post-merge");
    tmp.repo(&[], "exit 1\n");
    let out = tmp.swarm(&[
        "run",
        ".",
        "work",
        "../run",
        "true",
        "--no-auto-merge",
        "--post-merge",
        "touch ../hooked",
        "../task.md",
        "--",
        "sh",
    ]);
    let stderr = usage_error(&out);
    assert!(
        stderr.contains("--post-merge needs --auto-merge"),
        "{stderr}"
    );
    assert!(!tmp.0.join("run").exists());

    // A run whose only task failed has work for a resume to retry.
    let failed = tmp.swarm(&[
        "run",
        ".",
        "work",
        "../run",
        "true",
        "../task.md",
        "--",
        "sh",
    ]);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");
    let out = tmp.swarm(&["resume", "../run", "--post-merge", "touch ../hooked"]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{stderr}");
    assert!(
        stderr.contains("--post-merge needs --auto-merge"),
        "{stderr}"
    );
    assert!(!tmp.0.join("run-resume").exists(), "workers were started");
    assert!(!tmp.0.join("hooked").exists());
}

#[test]
fn resume_checks_its_option_values() {
    let tmp = Scratch::new("resume-values");
    tmp.repo(&[], "exit 1\n");
    for (args, problem) in [
        (
            &["resume", "../run", "--final-check", ""][..],
            "--final-check needs a non-empty value",
        ),
        (
            &["resume", "../run", "--post-merge=  "],
            "--post-merge needs a non-empty value",
        ),
        (
            &[
                "resume",
                "../run",
                "--final-check",
                "a",
                "--final-check",
                "b",
            ],
            "--final-check given more than once",
        ),
    ] {
        let stderr = usage_error(&tmp.swarm(args));
        assert!(stderr.contains(problem), "{stderr}");
    }
}

#[test]
fn inline_values_are_accepted_by_every_command() {
    let tmp = Scratch::new("inline");
    tmp.repo(&[], "exit 1\n");
    let failed = tmp.swarm(&[
        "run",
        ".",
        "work",
        "../run",
        "true",
        "../task.md",
        "--",
        "sh",
    ]);
    assert_eq!(failed.status.code(), Some(1), "{failed:?}");

    let page = tmp.0.join("page.html");
    let out = tmp.swarm(&["viz", "../run", &format!("--out={}", page.display())]);
    assert!(out.status.success(), "{out:?}");
    assert!(page.is_file());

    // The value reaches the option's own check instead of being called an
    // unknown option.
    let stderr = usage_error(&tmp.swarm(&["autopilot", ".", "--timeout=never"]));
    assert!(
        stderr.contains("--timeout needs") && stderr.contains("got 'never'"),
        "{stderr}"
    );
    let missing = tmp.0.join("no-such-run");
    for command in ["inspect", "next"] {
        let out = tmp.swarm(&[command, ".", &format!("--run={}", missing.display())]);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!stderr.contains("is not an option"), "{stderr}");
        assert!(stderr.contains("no-such-run"), "{stderr}");
    }
    let stderr = usage_error(&tmp.swarm(&["feedback", ".", "--until=someday"]));
    assert!(!stderr.contains("is not an option"), "{stderr}");
}

/// Task files unpacked from an archive or copied from a filesystem without
/// modes carry an execute bit; they are still task files.
#[test]
fn an_executable_markdown_file_is_a_task_file_not_the_test_command() {
    let tmp = Scratch::new("executable-task");
    tmp.repo(&[("swarm.toml", CONFIG, 0o644)], "echo ok > b.txt\n");
    fs::set_permissions(tmp.0.join("task.md"), fs::Permissions::from_mode(0o755)).unwrap();
    // Recognised by its front matter alone, whatever it is called.
    let fronted = tmp.0.join("fronted");
    fs::write(&fronted, "---\nname: fronted\n---\necho ok > c.txt\n").unwrap();
    fs::set_permissions(&fronted, fs::Permissions::from_mode(0o755)).unwrap();

    for (branch, run, first) in [
        ("work", "../run", "../task.md"),
        ("fronted", "../run-fronted", "../fronted"),
    ] {
        let flags = isolated(&tmp);
        let mut args = vec!["run", ".", branch, run, first];
        args.extend(flags.iter().map(String::as_str));
        args.extend(["--", "sh"]);
        let out = tmp.swarm(&args);
        assert!(out.status.success(), "{first}: {out:?}");
        let manifest = load_run_manifest(&tmp.0.join("repo").join(run)).unwrap();
        assert_eq!(manifest.test, "test -f a.txt", "{first}");
        assert_eq!(manifest.tasks.len(), 1, "{first}: {:?}", manifest.tasks);
    }
}

#[test]
fn an_executable_markdown_file_is_not_run_as_a_forgotten_test_command() {
    let tmp = Scratch::new("executable-forgotten");
    tmp.repo(&[], "echo ok > b.txt\n");
    fs::set_permissions(tmp.0.join("task.md"), fs::Permissions::from_mode(0o755)).unwrap();
    let out = tmp.swarm(&["run", ".", "work", "../run", "../task.md", "--", "sh"]);
    let stderr = usage_error(&out);
    assert!(
        stderr.contains("missing <test-command>: '../task.md' looks like a task file"),
        "{stderr}"
    );
    assert!(!tmp.0.join("run").exists());
}

#[test]
fn a_test_command_given_twice_is_refused_by_name() {
    let tmp = Scratch::new("test-twice");
    tmp.repo(&[], "echo ok > b.txt\n");
    for option in [&["--test", "test -f a.txt"][..], &["--test=test -f a.txt"]] {
        let mut args = vec!["run", ".", "work", "../run", "cargo test"];
        args.extend(option);
        args.extend(["../task.md", "--", "sh"]);
        let stderr = usage_error(&tmp.swarm(&args));
        assert!(
            stderr.contains("--test cannot be combined with the <test-command> word 'cargo test'"),
            "{stderr}"
        );
        assert!(!tmp.0.join("run").exists());
    }
}
