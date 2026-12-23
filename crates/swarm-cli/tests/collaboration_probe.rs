//! The trusted self-host collaboration check with Cargo's prebuilt binary.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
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
            "collaboration-probe-{}-{nonce}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }

    fn run(&self, swarm: &Path, fault: &str) -> Output {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/check-self-host.sh");
        Command::new("sh")
            .arg(source.canonicalize().unwrap())
            .arg("--collaboration-probe")
            .arg(swarm)
            .current_dir(&self.0)
            .env("TMPDIR", &self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .env("REAL_SWARM", env!("CARGO_BIN_EXE_swarm"))
            .env("PROBE_FAULT", fault)
            .env_remove("SWARM_WORKER_ID")
            .env_remove("SWARM_WORKER_INDEX")
            .output()
            .unwrap()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn rendered(output: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn probe_checks_real_combined_result() {
    let scratch = Scratch::new();
    let out = scratch.run(Path::new(env!("CARGO_BIN_EXE_swarm")), "");
    assert!(out.status.success(), "{}", rendered(&out));
    assert!(
        rendered(&out).contains("collaboration produced the expected user ID"),
        "{}",
        rendered(&out)
    );
}

#[test]
fn probe_rejects_false_success() {
    let scratch = Scratch::new();
    let green = scratch.0.join("always-green");
    // Preserve the real run's evidence, then corrupt one part and exit green.
    // A marker outside the probe's scratch survives its cleanup and confirms
    // that the corruption actually happened before the probe rejected it.
    fs::write(
        &green,
        r#"#!/bin/sh
set -eu
"$REAL_SWARM" "$@"
case "$PROBE_FAULT" in
    missing|wrong-field)
        git -C "$2" switch -q "$3"
        if [ "$PROBE_FAULT" = missing ]; then
            git -C "$2" rm -q decode.sh
        else
            printf 'sh backend.sh | sh decode.sh account_id\n' > "$2/frontend.sh"
            git -C "$2" add frontend.sh
        fi
        git -C "$2" commit -qm 'Corrupt combined result'
        ;;
    duplicate)
        cp "$4"/spawned/task-*.md "$4/spawned/task-duplicate.md"
        ;;
    jobs)
        echo agent-4 > "$PROBE_SIGNALS/job-overflow"
        ;;
    *) exit 2 ;;
esac
echo 'Run succeeded'
touch "$TMPDIR/$PROBE_FAULT-injected"
"#,
    )
    .unwrap();
    fs::set_permissions(&green, fs::Permissions::from_mode(0o700)).unwrap();

    for (fault, diagnostic) in [
        ("missing", "integration/collaboration is missing decode.sh"),
        (
            "wrong-field",
            "expected frontend output '42' for field user_id",
        ),
        (
            "duplicate",
            "spawn bound requires exactly one prerequisite task",
        ),
        ("jobs", "jobs bound exceeded (2)"),
    ] {
        let out = scratch.run(&green, fault);
        let detail = rendered(&out);
        assert!(
            scratch.0.join(format!("{fault}-injected")).is_file(),
            "{detail}"
        );
        assert!(!out.status.success(), "accepted {fault}\n{detail}");
        assert!(detail.contains(diagnostic), "{fault}\n{detail}");
    }
}
