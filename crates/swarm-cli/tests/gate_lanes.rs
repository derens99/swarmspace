#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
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
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "swarm-lanes-{}-{nonce}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let out = swarm_queue::process::git_command(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).unwrap()
}

fn rejects_recomposed_landing(reject_in_suite: bool) {
    let tmp = Scratch::new();
    let repo = tmp.0.join("repo");
    let run = tmp.0.join("run");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["config", "user.email", "test@localhost"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    for module in ["a", "b"] {
        fs::create_dir(repo.join(module)).unwrap();
        fs::write(
            repo.join(module).join("package.json"),
            format!(r#"{{"name":"{module}"}}"#),
        )
        .unwrap();
    }
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-qm", "base"]);

    let jest = tmp.0.join("jest");
    fs::write(
        &jest,
        r#"#!/bin/sh
set -e
if [ -f a/a.test.js ] && [ -f b/b.test.js ]; then
    test "$#" -eq 0
    test "$SWARM_CANDIDATE_SHA" = "$(git rev-parse HEAD)"
    test "$SWARM_BASE_SHA" = "$LANE_BASE"
    grep -Fqx a/a.test.js "$SWARM_CHANGED_FILES_FILE"
    grep -Fqx b/b.test.js "$SWARM_CHANGED_FILES_FILE"
    echo "$SWARM_CANDIDATE_SHA" > "$LANE_FIXTURE/composed"
    echo "both:$SWARM_TIER" >> "$LANE_FIXTURE/gates"
    if [ "$REJECT_IN_SUITE" = yes ]; then
        echo 'a and b are incompatible in the full suite'
        exit 1
    fi
elif [ -f a/a.test.js ]; then
    echo "a:$SWARM_TIER" >> "$LANE_FIXTURE/gates"
    touch "$LANE_FIXTURE/a-started"
    while [ ! -f "$LANE_FIXTURE/b-started" ]; do sleep 0.05; done
elif [ -f b/b.test.js ]; then
    echo "b:$SWARM_TIER" >> "$LANE_FIXTURE/gates"
    touch "$LANE_FIXTURE/b-started"
    while ! grep -q '^landed$' "$LANE_FIXTURE/run/agent-1/land-response" 2>/dev/null; do sleep 0.05; done
fi
"#,
    )
    .unwrap();
    fs::set_permissions(jest, fs::Permissions::from_mode(0o755)).unwrap();
    let task_a = tmp.0.join("a.md");
    let task_b = tmp.0.join("b.md");
    let accept_a = if reject_in_suite {
        ""
    } else {
        "---\naccept: test ! -e b/b.test.js\n---\n"
    };
    fs::write(
        &task_a,
        format!("{accept_a}### SCRIPT\necho a > a/a.test.js\nsh .swarm/land\n"),
    )
    .unwrap();
    let land_b = if reject_in_suite {
        "sh .swarm/land"
    } else {
        // Retry on the newer tip, then let automatic submission try the same change.
        "sh .swarm/land || sh .swarm/land || true"
    };
    fs::write(
        &task_b,
        format!("### SCRIPT\necho b > b/b.test.js\n{land_b}\n"),
    )
    .unwrap();

    let path = std::env::join_paths(
        std::iter::once(tmp.0.clone())
            .chain(std::env::split_paths(&std::env::var_os("PATH").unwrap())),
    )
    .unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .env("SWARM_HOME", tmp.0.join("home"))
        .args(["run"])
        .arg(&repo)
        .arg("integration/check")
        .arg(&run)
        .args([
            "jest",
            "--land",
            "--gate-lanes",
            "2",
            "--jobs",
            "2",
            "--affected-tests",
            "--no-slots",
            "--no-broker",
            "--no-governor",
            "--no-memory",
            "--test-timeout",
            "20",
            "--timeout",
            "30",
        ])
        .arg(task_a)
        .arg(task_b)
        .args([
            "--",
            "sh",
            "-c",
            "awk 'found { print } /^### SCRIPT$/ { found = 1 }' | sh -se",
        ])
        .env("PATH", path)
        .env("LANE_FIXTURE", &tmp.0)
        .env("LANE_BASE", git(&repo, &["rev-parse", "HEAD"]).trim())
        .env(
            "REJECT_IN_SUITE",
            if reject_in_suite { "yes" } else { "no" },
        )
        .output()
        .unwrap();

    let report = fs::read_to_string(run.join("results.tsv")).unwrap();
    let gates = fs::read_to_string(tmp.0.join("gates")).unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}\n{report}\n{gates}");
    assert!(report.contains("agent-1\taccepted\t"), "{report}");
    let accepted = report
        .lines()
        .filter(|line| line.starts_with("agent-") && line.split('\t').nth(1) == Some("accepted"))
        .count();
    assert_eq!(accepted, 1, "{report}");
    assert!(gates.contains("a:fast\n"), "{gates}");
    assert!(gates.contains("b:fast\n"), "{gates}");
    assert_eq!(gates.lines().last(), Some("both:full"), "{gates}");
    assert_eq!(
        gates.matches("both:full\n").count(),
        if reject_in_suite { 1 } else { 3 },
        "{gates}"
    );
    assert_eq!(
        git(&repo, &["diff", "--name-only", "HEAD", "integration/check"]),
        "a/a.test.js\n"
    );
    let failure = fs::read_to_string(run.join("agent-2/test.log")).unwrap();
    let expected = if reject_in_suite {
        "a and b are incompatible in the full suite"
    } else {
        assert!(report.contains("agent-2\ttests_failed\t"), "{report}");
        "ACCEPTANCE CHECK FAILED for agent-1"
    };
    assert!(failure.contains(expected), "{failure}");
}

#[test]
fn recomposed_lane_runs_the_full_gate_even_with_affected_tests_enabled() {
    rejects_recomposed_landing(true);
}

#[test]
fn recomposed_lane_preserves_the_other_landed_tasks_acceptance_check() {
    rejects_recomposed_landing(false);
}
