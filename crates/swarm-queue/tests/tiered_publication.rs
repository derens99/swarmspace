use std::fs;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use swarm_queue::lifecycle::{load_run_manifest, pending_tasks_for_resume, verified_resume_base};
use swarm_queue::pr::{build_pr_report, open_github_pr, PrOptions};
use swarm_queue::publish::PublishPolicy;
use swarm_queue::viz::load_run_state_json;
use swarm_queue::{run_with_context, RunContext, RunOptions};

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    run: PathBuf,
    base: String,
}

#[derive(PartialEq)]
enum StopAt {
    BeforeFullGate,
    DuringFullGate,
    WatermarkWriteError,
}

impl Fixture {
    fn new() -> Self {
        static NONCE: AtomicUsize = AtomicUsize::new(0);
        let nonce = NONCE.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "swarm-tiered-publish-{}-{nonce}",
            std::process::id()
        ));
        let repo = root.join("repo");
        fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "--quiet", "-b", "trunk"]);
        git(&repo, &["config", "user.name", "Swarm Test"]);
        git(&repo, &["config", "user.email", "test@localhost"]);
        git(&repo, &["config", "commit.gpgsign", "false"]);
        git(&repo, &["commit", "--quiet", "--allow-empty", "-m", "base"]);
        let base = git(&repo, &["rev-parse", "HEAD"]);
        Self {
            run: root.join("run"),
            root,
            repo,
            base,
        }
    }

    fn assert_publication(&self, ref_name: &str) {
        let objects = self.run.join("objects.git");
        let verified = git(&objects, &["rev-parse", "refs/swarm/verified-watermark"]);
        let fast = git(&objects, &["rev-parse", "refs/swarm/fast-tip"]);
        assert_ne!(verified, self.base, "the first train passed its full gate");
        assert_ne!(verified, fast, "the second train still needs a full gate");
        assert_eq!(git(&self.repo, &["rev-parse", ref_name]), verified);
        assert_eq!(
            git(&self.repo, &["ls-tree", "--name-only", ref_name]),
            "verified.txt"
        );
        assert_eq!(
            fs::read_to_string(self.run.join("tip")).unwrap().trim(),
            fast
        );
        assert_eq!(git(&objects, &["rev-parse", &format!("{fast}^")]), verified);
        assert_eq!(
            git(&objects, &["show", &format!("{fast}:pending.txt")]),
            "pending"
        );
        assert!(git(&objects, &["for-each-ref", "refs/swarm/quarantine"]).is_empty());
    }

    fn run(&self, policy: Option<PublishPolicy>, stop_at: StopAt) -> std::io::Result<bool> {
        let first = self.root.join("first.sh");
        fs::write(&first, "echo verified > verified.txt\n").unwrap();
        let second = self.root.join("second.sh");
        let watermark_log = self.run.join("watermark.tsv");
        let damage = if stop_at == StopAt::WatermarkWriteError {
            format!("rm \"{0}\" && mkdir \"{0}\"\n", watermark_log.display())
        } else {
            String::new()
        };
        fs::write(
            &second,
            format!(
                "set -e\nwhile [ ! -f \"{}\" ]; do sleep 0.03; done\n{damage}echo pending > pending.txt\n",
                watermark_log.display()
            ),
        )
        .unwrap();
        let mut tasks = vec![first.display().to_string(), second.display().to_string()];
        if stop_at == StopAt::BeforeFullGate {
            let blocker = self.root.join("blocker.sh");
            fs::write(&blocker, "sleep 120\n").unwrap();
            tasks.push(blocker.display().to_string());
        }
        let runner = ["sh".to_owned()];
        let full_started = self.root.join("full-started");
        let full = format!(
            "if [ -f pending.txt ]; then touch \"{}\"; sleep 120; fi",
            full_started.display()
        );
        let ctx = RunContext::isolated(true);
        let options = RunOptions {
            repo: &self.repo,
            branch: "integrated",
            directory: &self.run,
            test: &full,
            tasks: &tasks,
            runner: &runner,
            fast_test: Some("if [ ! -f pending.txt ]; then exit 86; fi"),
            publish_policy: policy,
            sync_trunk: Some("trunk"),
            max_train_size: Some(1),
            use_broker: false,
            use_governor: false,
            use_slots: false,
            disk_floor_gb: Some(0.01),
            timeout: Some(Duration::from_secs(60)),
            test_timeout: Some(Duration::from_secs(60)),
            sandbox_mode: (stop_at == StopAt::WatermarkWriteError)
                .then_some(swarm_queue::SandboxMode::Off),
            ..RunOptions::default()
        };
        if stop_at == StopAt::WatermarkWriteError {
            return run_with_context(options, &ctx);
        }
        thread::scope(|scope| {
            let run = scope.spawn(|| run_with_context(options, &ctx));
            let deadline = Instant::now() + Duration::from_secs(45);
            let results = self.run.join("results.tsv");
            let stop_point_reached = || match stop_at {
                StopAt::BeforeFullGate => fs::read_to_string(&results).is_ok_and(|rows| {
                    rows.lines()
                        .any(|line| line.starts_with("agent-2\taccepted\t"))
                }),
                StopAt::DuringFullGate => full_started.exists(),
                StopAt::WatermarkWriteError => unreachable!("run returns the write error"),
            };
            while !stop_point_reached() && !run.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(20));
            }
            ctx.request_stop();
            let result = run.join().unwrap();
            assert!(
                stop_point_reached(),
                "run never reached its stop point: {result:?}"
            );
            if stop_at == StopAt::BeforeFullGate {
                assert!(!full_started.exists(), "stop request raced the full gate");
            }
            result
        })
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = swarm_queue::process::git_command(repo)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

#[test]
fn interruption_before_the_full_gate_publishes_only_the_verified_prefix() {
    let fixture = Fixture::new();
    assert!(!fixture.run(None, StopAt::BeforeFullGate).unwrap());
    fixture.assert_publication("refs/heads/integrated");
}

#[test]
fn interrupted_full_gate_stages_only_the_verified_prefix() {
    let fixture = Fixture::new();
    git(&fixture.repo, &["branch", "integrated"]);
    assert!(!fixture
        .run(Some(PublishPolicy::StageRef), StopAt::DuringFullGate)
        .unwrap());
    fixture.assert_publication("refs/swarm/staged/integrated");
    assert_eq!(
        git(&fixture.repo, &["rev-parse", "refs/heads/integrated"]),
        fixture.base
    );
    let results = fs::read_to_string(fixture.run.join("results.tsv")).unwrap();
    assert!(
        results.contains("# staged\trefs/swarm/staged/integrated\t"),
        "{results}"
    );
    assert!(!results.contains("# published\t"), "{results}");
    let manifest = load_run_manifest(&fixture.run).unwrap();
    assert_eq!(
        pending_tasks_for_resume(&fixture.run, &manifest).unwrap(),
        manifest.tasks[1..]
    );
    assert_eq!(
        verified_resume_base(&fixture.run, &manifest).unwrap(),
        git(
            &fixture.repo,
            &["rev-parse", "refs/swarm/staged/integrated"]
        )
    );
    let pr = build_pr_report(&fixture.run, &PrOptions::default()).unwrap();
    assert_eq!(pr.title, "Swarm: integrated (1/2 tasks staged)");
    assert!(pr.body.contains("## Staged Blocks"));
    assert!(pr.body.contains("refs/swarm/staged/integrated"));
    assert!(open_github_pr(&pr, &PrOptions::default())
        .unwrap_err()
        .to_string()
        .contains("staged"));
    let viz = load_run_state_json(&fixture.run).unwrap();
    assert!(
        viz.contains("\"status\":\"staged\",\"ref_name\":\"refs/swarm/staged/integrated\""),
        "{viz}"
    );
    assert!(viz.contains("\"can_resume\":true"), "{viz}");
    assert!(
        viz.contains("\"agent\":\"agent-2\",\"outcome\":\"unverified\""),
        "{viz}"
    );
    // A crashed process may leave only the provisional landing rows.
    let provisional = results
        .lines()
        .take_while(|line| !line.starts_with("# task_final"))
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(fixture.run.join("results.tsv"), &provisional).unwrap();
    assert_eq!(
        pending_tasks_for_resume(&fixture.run, &manifest).unwrap(),
        manifest.tasks[1..]
    );
    // Older runs with --sync-trunk could stage the fast tail after an interrupt.
    let objects = fixture.run.join("objects.git");
    let fast = git(&objects, &["rev-parse", "refs/swarm/fast-tip"]);
    let verified = git(&objects, &["rev-parse", "refs/swarm/verified-watermark"]);
    assert_ne!(fast, verified);
    fs::write(
        fixture.run.join("results.tsv"),
        format!("{provisional}\n# staged\trefs/swarm/staged/integrated\t{fast}\n# published\trefs/heads/integrated\t{fast}\n"),
    )
    .unwrap();
    assert_eq!(
        verified_resume_base(&fixture.run, &manifest).unwrap(),
        verified
    );
    assert_eq!(
        pending_tasks_for_resume(&fixture.run, &manifest).unwrap(),
        manifest.tasks[1..]
    );
}

#[test]
fn train_error_preserves_pending_tip_without_promoting_it_during_trunk_sync() {
    let fixture = Fixture::new();
    assert!(fixture.run(None, StopAt::WatermarkWriteError).is_err());
    fixture.assert_publication("refs/heads/integrated");
}
