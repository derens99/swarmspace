#![cfg(unix)]

//! Behaviour of `scripts/gate-sandbox.sh`, the gate wrapper the repository
//! ships. Each test returns early (and passes) when the platform's sandbox
//! tool is absent, or when this test already runs inside a sandbox.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(base: &Path, label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = base.join(format!(
            "gate-sandbox-{label}-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../scripts/gate-sandbox.sh")
        .canonicalize()
        .unwrap()
}

fn sandbox_tool_present() -> bool {
    if cfg!(target_os = "macos") {
        Path::new("/usr/bin/sandbox-exec").is_file()
    } else if cfg!(target_os = "linux") {
        std::env::var_os("PATH").is_some_and(|paths| {
            std::env::split_paths(&paths).any(|dir| dir.join("bwrap").is_file())
        })
    } else {
        false
    }
}

/// True when the test should pass without checking anything.
fn skip() -> bool {
    let skip = std::env::var("SWARM_GATE_SANDBOX").as_deref() == Ok("1") || !sandbox_tool_present();
    assert!(
        !skip || !matches!(std::env::var("CI").as_deref(), Ok("1" | "true")),
        "CI requires a non-nested sandbox-exec or bwrap"
    );
    skip
}

/// Run the wrapper with `args` from `cwd`. The inherited sandbox variables are
/// removed so that only `env` configures it.
fn run_wrapper(cwd: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    Command::new("sh")
        .arg(script())
        .args(args)
        .current_dir(cwd)
        .env_remove("CARGO_TARGET_DIR")
        .env_remove("SWARM_GATE_SANDBOX_WRITE")
        .env_remove("SWARM_GATE_SANDBOX")
        .env_remove("SWARM_GATE_SANDBOX_OPTIONAL")
        .envs(env.iter().copied())
        .output()
        .unwrap()
}

/// A working directory and a directory outside the sandbox's writable list.
fn fixtures(label: &str) -> (Scratch, Scratch) {
    let work = Scratch::new(&std::env::temp_dir(), &format!("{label}-work"));
    let outside = Scratch::new(
        Path::new(env!("CARGO_TARGET_TMPDIR")),
        &format!("{label}-outside"),
    );
    (work, outside)
}

#[test]
fn write_inside_the_working_directory_succeeds() {
    if skip() {
        return;
    }
    let (work, _outside) = fixtures("inside");
    let out = run_wrapper(&work.0, &["sh", "-c", "echo ok > inside.txt"], &[]);
    assert!(out.status.success(), "{out:?}");
    assert!(work.0.join("inside.txt").is_file());
}

#[test]
fn gate_manifest_can_be_created_without_granting_the_run_directory() {
    if skip() {
        return;
    }
    let (work, outside) = fixtures("manifest");
    let dir = outside.0.join("gate.tmp");
    fs::create_dir(&dir).unwrap();
    let manifest = dir.join("test.manifest");
    let other = outside.0.join("record.tsv");
    let out = run_wrapper(
        &work.0,
        &[
            "sh",
            "-c",
            r#"echo ok > "$SWARM_TEST_MANIFEST" && ! (echo x > "$OTHER")"#,
        ],
        &[
            ("SWARM_TEST_MANIFEST", manifest.to_str().unwrap()),
            ("OTHER", other.to_str().unwrap()),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert_eq!(fs::read_to_string(manifest).unwrap(), "ok\n");
    assert!(!other.exists());
}

#[test]
fn write_outside_the_sandbox_fails() {
    if skip() {
        return;
    }
    let (work, outside) = fixtures("denied");
    let target = outside.0.join("escaped.txt");
    let out = run_wrapper(
        &work.0,
        &["sh", "-c", "echo x > \"$TARGET\""],
        &[("TARGET", target.to_str().unwrap())],
    );
    assert!(!out.status.success(), "write outside should fail: {out:?}");
    assert!(!target.exists(), "the file must not be created");
}

#[test]
fn write_outside_succeeds_when_listed_in_sandbox_write() {
    if skip() {
        return;
    }
    let (work, outside) = fixtures("listed");
    let target = outside.0.join("allowed.txt");
    let out = run_wrapper(
        &work.0,
        &["sh", "-c", "echo x > \"$TARGET\""],
        &[
            ("TARGET", target.to_str().unwrap()),
            ("SWARM_GATE_SANDBOX_WRITE", outside.0.to_str().unwrap()),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(target.is_file());
}

#[test]
fn exit_status_is_the_commands() {
    if skip() {
        return;
    }
    let (work, _outside) = fixtures("status");
    let out = run_wrapper(&work.0, &["sh", "-c", "exit 7"], &[]);
    assert_eq!(out.status.code(), Some(7), "{out:?}");
}

#[test]
fn no_arguments_exits_2_with_usage() {
    if skip() {
        return;
    }
    let (work, _outside) = fixtures("usage");
    let out = run_wrapper(&work.0, &[], &[]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("usage"),
        "{out:?}"
    );
}

#[test]
fn nested_wrapper_runs_the_command_unsandboxed() {
    if skip() {
        return;
    }
    let (work, outside) = fixtures("nested");
    let target = outside.0.join("nested.txt");
    let out = run_wrapper(
        &work.0,
        &["sh", "-c", "echo x > \"$TARGET\""],
        &[
            ("TARGET", target.to_str().unwrap()),
            ("SWARM_GATE_SANDBOX", "1"),
        ],
    );
    assert!(out.status.success(), "{out:?}");
    assert!(target.is_file());
}
