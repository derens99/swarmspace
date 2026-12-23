#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "rust-acceptance-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(path.join("bin")).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn fixture(fake_cargo: &str) -> Scratch {
    let scratch = Scratch::new();
    let cargo = scratch.0.join("bin/cargo");
    fs::write(&cargo, format!("#!/bin/sh\n{fake_cargo}\n")).unwrap();
    let mut permissions = fs::metadata(&cargo).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(cargo, permissions).unwrap();
    scratch
}

fn run(scratch: &Scratch, args: &[&str]) -> Output {
    let script =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../scripts/accept-rust-test.sh");
    Command::new("sh")
        .arg(script)
        .args(args)
        .env(
            "PATH",
            format!("{}:/usr/bin:/bin", scratch.0.join("bin").display()),
        )
        .env("CALL_LOG", scratch.0.join("calls"))
        .output()
        .unwrap()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn requires_exact_passing_test() {
    let scratch = fixture(
        r#"printf '%s\n' "$*" >> "$CALL_LOG"
            case "$*" in
                *ignored*) printf '%s\n' 'test ignored ... ignored' ;;
                *zero*) printf '%s\n' 'running 0 tests' ;;
                *substring*) printf '%s\n' 'prefix test substring ... ok suffix' ;;
                *) name=$(printf '%s\n' "$*" | awk '{print $(NF-2)}'); printf 'test %s ... ok\n' "$name" ;;
            esac"#,
    );
    let log = scratch.0.join("calls");
    let both = run(&scratch, &["pkg", "unit_tests", "alpha", "beta"]);
    assert!(both.status.success(), "{}", stderr(&both));
    let calls = fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("--test unit_tests alpha -- --exact"),
        "{calls}"
    );
    assert!(
        calls.contains("--test unit_tests beta -- --exact"),
        "{calls}"
    );

    let library = run(&scratch, &["pkg", "lib", "module::case"]);
    assert!(library.status.success(), "{}", stderr(&library));
    let calls = fs::read_to_string(log).unwrap();
    assert!(calls.contains("--lib module::case -- --exact"), "{calls}");

    for name in ["ignored", "zero", "substring"] {
        let failed = run(&scratch, &["pkg", "lib", name]);
        assert!(!failed.status.success());
        assert!(stderr(&failed).contains(name), "{}", stderr(&failed));
    }
    let missing = run(&scratch, &["pkg", "lib"]);
    assert_eq!(missing.status.code(), Some(2));
}

#[test]
fn propagates_cargo_failure() {
    let scratch = fixture("printf '%s\\n' 'test misleading ... ok'; exit 1");
    let output = run(&scratch, &["pkg", "lib", "misleading"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("misleading"),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("cargo exit 1"),
        "{}",
        stderr(&output)
    );
    assert!(
        stderr(&output).contains("test misleading ... ok"),
        "{}",
        stderr(&output)
    );
}
