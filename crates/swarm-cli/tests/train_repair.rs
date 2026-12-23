//! End-to-end train isolation and the single repair of an exited worker.
#![cfg(unix)]

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

use swarm_queue::process::git_command;

struct Fixture(PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Fixture {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "swarm-train-repair-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let fixture = Self(root.canonicalize().unwrap());
        let repo = fixture.0.join("repo");
        fs::create_dir(&repo).unwrap();
        fixture.git(&["init", "-q", "-b", "main"]);
        // Allow ready peers to coalesce without sleeps or a chosen arrival order.
        fs::write(repo.join("swarm.toml"), "[calibration]\nwarm_s = 60.0\n").unwrap();
        fs::write(repo.join("format.sh"), "echo base\n").unwrap();
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-qm", "base"]);
        fixture
    }

    fn git(&self, args: &[&str]) -> String {
        let output = git_command(&self.0.join("repo"))
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn run(&self, tasks: &[&str], gate: &str, runner: &str, expected: i32) -> String {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
        cmd.current_dir(&self.0)
            .env("SWARM_HOME", self.0.join("home"))
            .env("CALLS", self.0.join("calls"))
            .args(["run", "repo", "integration/test", "run", gate])
            .args(["--train", "--repair", "--no-auto-merge", "--jobs", "2"])
            .args(["--no-slots", "--no-broker", "--no-governor"])
            .args(["--gate-cache-dir", "cache"])
            .args(["--protect-mode", "identity"]);
        for (idx, task) in tasks.iter().enumerate() {
            let path = self.0.join(format!("task-{idx}.md"));
            fs::write(&path, task).unwrap();
            cmd.arg(path);
        }
        let script = format!(
            r#"set -e
input=$(cat)
case "$input" in
    *"You are the integrator"*) phase=repair ;;
    *) phase=worker ;;
esac
echo "$SWARM_WORKER_ID $phase" >> "$CALLS"
{runner}"#
        );
        let out = cmd.args(["--", "sh", "-c", &script]).output().unwrap();
        assert_eq!(out.status.code(), Some(expected), "{out:?}");
        self.read("run/results.tsv")
    }
}

const FORMAT_GATE: &str = r#"echo "formatter tier=$SWARM_TIER"
if test "$(sh format.sh)" = broken; then
    echo 'format.sh:1: error: broken formatter'
    exit 1
fi"#;

const IDENTITY_GATE: &str = r#"echo '{"id":"suite::stable","outcome":"pass"}' > "$SWARM_TEST_MANIFEST"
if ! test -f removed; then
    echo '{"id":"suite::formatter","outcome":"pass"}' >> "$SWARM_TEST_MANIFEST"
fi"#;

#[test]
fn isolated_formatter_repairs_on_the_landed_peer_and_unblocks_its_dependent() {
    let f = Fixture::new("format");
    let report = f.run(
        &[
            "---\nname: format\naccept: test \"$(sh format.sh)\" = fixed\n---\nFix the formatter.",
            "---\nname: peer\n---\nAdd peer.",
            "---\nname: client\ndepends_on: [format]\n---\nUse the formatter.",
        ],
        FORMAT_GATE,
        r#"case "$SWARM_WORKER_ID $phase" in
    "agent-1 worker") echo 'echo broken' > format.sh ;;
    "agent-1 repair")
        echo "$input" | grep -q 'broken formatter'
        test -f peer
        test "$(sh format.sh)" = broken
        echo 'echo fixed' > format.sh ;;
    "agent-2 worker") echo good > peer ;;
    "agent-3 worker") sh format.sh > output ;;
    *) exit 1 ;;
esac"#,
        0,
    );
    assert!(report.contains("agent-1\taccepted\t"), "{report}");
    assert_eq!(report.matches("\ttrain+repair\t").count(), 1, "{report}");
    assert!(report.contains("landed=3\tsubmitted=3"), "{report}");
    assert!(
        report.contains("rejected=0\tunioned=0\trepaired=1"),
        "{report}"
    );
    let mut calls: Vec<_> = f.read("calls").lines().map(str::to_owned).collect();
    calls.sort();
    assert_eq!(
        calls,
        [
            "agent-1 repair",
            "agent-1 worker",
            "agent-2 worker",
            "agent-3 worker"
        ]
    );
    let log = f.read("run/agent-1/test-after-repair.log");
    assert!(log.contains("formatter tier=full"), "{log}");
    assert!(log.contains("acceptance check for agent-1 passed"), "{log}");
    assert_eq!(f.git(&["show", "integration/test:output"]), "fixed\n");
    assert_eq!(f.git(&["show", "integration/test:peer"]), "good\n");
}

#[test]
fn solo_train_rechecks_the_repair_once_even_when_it_still_fails() {
    let f = Fixture::new("bound");
    let report = f.run(
        &["Fix the formatter."],
        FORMAT_GATE,
        r#"echo 'echo broken' > format.sh
if test "$phase" = repair; then echo '# still broken' >> format.sh; fi"#,
        1,
    );
    assert_eq!(f.read("calls"), "agent-1 worker\nagent-1 repair\n");
    assert!(f
        .read("run/agent-1/test-after-repair.log")
        .contains("broken formatter"));
    assert!(report.contains("agent-1\ttests_failed\t"), "{report}");
    assert!(report.contains("landed=0\tsubmitted=1"), "{report}");
    assert!(
        report.contains("rejected=1\tunioned=0\trepaired=0"),
        "{report}"
    );
    assert!(report.contains("\tgates=3\t"), "{report}");
}

#[test]
fn solo_identity_rejection_preserves_the_reason_and_blocks_the_dependent() {
    let f = Fixture::new("identity");
    let report = f.run(
        &[
            "---\nname: remove\n---\nRemove a test.",
            "---\nname: client\ndepends_on: [remove]\n---\nUse the change.",
        ],
        IDENTITY_GATE,
        "echo missing > removed",
        1,
    );
    assert_eq!(f.read("calls"), "agent-1 worker\n");
    let reason = "baseline passing test missing or deleted: suite::formatter";
    let next = Command::new(env!("CARGO_BIN_EXE_swarm"))
        .current_dir(&f.0)
        .env("SWARM_HOME", f.0.join("home"))
        .args(["next", "repo", "--run", "run"])
        .output()
        .unwrap();
    let text = String::from_utf8(next.stdout).unwrap();
    assert!(
        text.contains(reason) && text.contains("dependency_failed"),
        "{text}"
    );
    assert!(report.contains("agent-1\tprotected\t"), "{report}");
    assert!(report.contains("agent-2\tdependency_failed\t"), "{report}");
    assert!(
        report.lines().any(
            |line| line.starts_with("# task_final\tagent-1\tprotected\t") && line.contains(reason)
        ),
        "{report}"
    );
    let log = f.read("run/agent-1/integrity.log");
    assert!(
        log.starts_with("protected\n") && log.contains(reason),
        "{log}"
    );
    let events = f.read("run/events.jsonl");
    assert!(
        events.lines().any(|line| line
            .contains(r#""event":"block_rejected","agent":"agent-1","outcome":"protected""#)
            && line.contains(reason)),
        "{events}"
    );
}

#[test]
fn fixing_acceptance_cannot_bypass_identity_protection() {
    let f = Fixture::new("repair-guard");
    let report = f.run(
        &["---\naccept: test -f feature\n---\nAdd feature."],
        IDENTITY_GATE,
        r#"if test "$phase" = worker; then
    echo todo > draft
else
    echo ready > feature
    echo missing > removed
fi"#,
        1,
    );
    assert_eq!(f.read("calls"), "agent-1 worker\nagent-1 repair\n");
    assert!(report.contains("agent-1\tprotected\t"), "{report}");
    assert!(report.contains("suite::formatter"), "{report}");
    assert!(report.contains("repaired=0"), "{report}");
}

#[test]
fn an_acceptance_command_that_cannot_run_never_triggers_repair() {
    let f = Fixture::new("infra");
    let report = f.run(
        &["---\naccept: exit 126\n---\nAdd feature."],
        "true",
        "echo ready > feature",
        1,
    );
    assert_eq!(f.read("calls"), "agent-1 worker\n");
    assert!(report.contains("agent-1\ttests_failed\t"), "{report}");
}

#[test]
fn early_acceptance_guides_repair_before_the_full_gate() {
    let f = Fixture::new("early-repair");
    let report = f.run(
        &["---\naccept_first: true\naccept: test -f feature\n---\nAdd feature."],
        r#"echo "gate $SWARM_TIER" >> "$CALLS"
test ! -f draft || test -f feature"#,
        r#"if test "$phase" = worker; then
    touch draft
else
    printf '%s\n' "$input" | grep -Fq 'ACCEPTANCE CHECK FAILED for agent-1'
    printf '%s\n' "$input" | grep -iq 'incomplete'
    touch feature
fi"#,
        0,
    );
    assert!(report.contains("\ttrain+repair\t"), "{report}");
    let calls = f.read("calls");
    assert_eq!(calls.lines().count(), 4, "{calls}");
    assert!(
        calls.ends_with("agent-1 worker\nagent-1 repair\ngate full\n"),
        "{calls}"
    );
    let summary = f.read("run/summary.json");
    for field in [
        "\"accept_first_runs\": 2",
        "\"accept_first_failures\": 1",
        "\"accept_runs\": 1",
    ] {
        assert!(summary.contains(field), "{summary}");
    }
}

#[test]
fn seeded_identity_rejects_a_green_gate_that_stops_reporting_tests() {
    let f = Fixture::new("missing-manifest");
    let report = f.run(
        &["Change a source file."],
        r#"if ! test -e changed; then
            echo '{"id":"suite::stable","outcome":"pass"}' > "$SWARM_TEST_MANIFEST"
        fi"#,
        "touch changed",
        1,
    );
    assert!(report.contains("protected"), "{report}");
}

#[test]
fn waived_removal_does_not_reject_a_later_serial_task() {
    let f = Fixture::new("serial-waiver");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
    cmd.current_dir(&f.0)
        .env("SWARM_HOME", f.0.join("home"))
        .args(["run", "repo", "integration/test", "run", IDENTITY_GATE])
        .args([
            "--no-auto-merge",
            "--no-slots",
            "--no-broker",
            "--no-governor",
            "--jobs",
            "1",
            "--protect-mode",
            "identity",
        ]);
    for (name, text) in [
        (
            "remove",
            "---\nname: remove\nallow_test_changes: [suite::formatter]\n---\nRemove obsolete test.",
        ),
        (
            "after",
            "---\nname: after\ndepends_on: [remove]\n---\nAdd a file.",
        ),
    ] {
        let path = f.0.join(name);
        fs::write(&path, text).unwrap();
        cmd.arg(path);
    }
    let out = cmd
        .args([
            "--",
            "sh",
            "-c",
            "cat >/dev/null; if test -e removed; then touch after; else touch removed; fi",
        ])
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    assert!(f
        .git(&["ls-tree", "--name-only", "integration/test"])
        .lines()
        .any(|name| name == "after"));
}
