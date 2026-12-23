//! End-to-end tests of the gate cache, moving-trunk sync, saved run flags and
//! live worker intervention, on real temporary Git repositories.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use swarm_queue::lifecycle::{load_run_flags, load_run_manifest, save_run_flags};
use swarm_queue::publish::PublishPolicy;
use swarm_queue::{control, run_with_context, run_with_options, Run, RunContext, RunOptions};

static NONCE: AtomicU64 = AtomicU64::new(1);

struct Fixture(PathBuf);

impl Fixture {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!(
            "swarm-wave4-{name}-{}-{}",
            std::process::id(),
            NONCE.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("repo")).unwrap();
        let fixture = Self(root);
        let repo = fixture.repo();
        git(&repo, &["init", "--quiet"]);
        git(&repo, &["checkout", "--quiet", "-b", "trunk"]);
        fs::write(repo.join("README.md"), "base\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "--quiet", "-m", "base"]);
        fixture
    }

    fn repo(&self) -> PathBuf {
        self.0.join("repo")
    }

    fn task(&self, name: &str) -> Vec<String> {
        let path = self.0.join(format!("{name}.md"));
        fs::write(&path, "do the work\n").unwrap();
        vec![path.to_string_lossy().into_owned()]
    }

    fn run(
        &self,
        name: &str,
        script: &str,
        test: &str,
        configure: impl FnOnce(&mut RunOptions<'_>),
    ) -> io::Result<bool> {
        let (repo, directory) = (self.repo(), self.0.join(name));
        let tasks = self.task(name);
        let runner = ["sh".to_owned(), "-c".to_owned(), script.to_owned()];
        let mut options = RunOptions::from(Run {
            repo: &repo,
            branch: name,
            directory: &directory,
            test,
            tasks: &tasks,
            runner: &runner,
            union: false,
            repair: false,
            protect: None,
            land: false,
            timeout: Some(Duration::from_secs(60)),
            test_timeout: Some(Duration::from_secs(60)),
            jobs: None,
            cold_gate: false,
        });
        configure(&mut options);
        run_with_context(options, &RunContext::isolated(true))
    }

    fn read(&self, file: &str) -> String {
        fs::read_to_string(self.0.join(file)).unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = swarm_queue::process::git_command(repo)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A runner script that commits `text` to `file` on the source repo's trunk
/// while the run is in flight.
fn move_trunk(repo: &Path, file: &str, text: &str) -> String {
    format!(
        "(cd '{}' && echo {text} > {file} && git add {file} && \
         git -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false commit -qm moved)",
        repo.display()
    )
}

#[test]
fn identical_runs_share_gate_verdicts() {
    let fixture = Fixture::new("cache");
    // Leaked because the options the closure edits may outlive any local.
    let cache: &'static Path = Box::leak(fixture.0.join("cache").into_boxed_path());
    let ran = fixture.0.join("gate-runs");
    let test = format!("echo ran >> '{}'", ran.display());
    for name in ["first", "second"] {
        let green = fixture
            .run(name, "echo hello > hello.txt", &test, |options| {
                options.gate_cache_dir = Some(cache);
            })
            .unwrap();
        assert!(green);
    }
    assert!(fixture
        .read("first/summary.json")
        .contains("\"gate_cache_hits\": 0,"));
    // The baseline and the candidate are both answered from the cache.
    let summary = fixture.read("second/summary.json");
    assert!(summary.contains("\"gate_cache_hits\": 2,"), "{summary}");
    assert!(summary.contains("\"gate_cache_saved_s\": "), "{summary}");
    assert_eq!(fixture.read("gate-runs").lines().count(), 2);
}

#[test]
fn landed_work_is_rebased_onto_a_moved_trunk_and_retested() {
    let fixture = Fixture::new("trunk");
    let repo = fixture.repo();
    let script = format!(
        "echo mine > mine.txt && {}",
        move_trunk(&repo, "theirs.txt", "theirs")
    );
    let seen = fixture.0.join("seen");
    let test = format!("LC_ALL=C ls -1 >> '{}'", seen.display());
    let green = fixture
        .run("synced", &script, &test, |options| {
            options.sync_trunk = Some("trunk");
            options.sandbox_mode = Some(swarm_queue::SandboxMode::Off);
        })
        .unwrap();
    assert!(green);
    git(&repo, &["merge-base", "--is-ancestor", "trunk", "synced"]);
    assert_eq!(git(&repo, &["show", "synced:mine.txt"]), "mine");
    assert_eq!(git(&repo, &["show", "synced:theirs.txt"]), "theirs");
    assert!(fixture
        .read("synced/results.tsv")
        .contains("# trunk_synced"));
    // The last gate saw both changes together.
    assert!(fixture.read("seen").ends_with("mine.txt\ntheirs.txt\n"));
}

#[test]
fn rebased_publication_rechecks_acceptance_with_a_warm_gate_cache() {
    for cas in [false, true] {
        let fixture = Fixture::new(if cas { "accept-cas" } else { "accept-trunk" });
        let repo = fixture.repo();
        let base = git(&repo, &["rev-parse", "HEAD"]);
        let cache: &'static Path = Box::leak(fixture.0.join("cache").into_boxed_path());
        let script = format!(
            "echo mine > mine.txt && {}",
            move_trunk(&repo, "outside.txt", "outside")
        );
        for (name, checked) in [("warm", false), ("checked", true)] {
            let green = fixture
                .run(name, &script, "test -f README.md", |options| {
                    options.gate_cache_dir = Some(cache);
                    options.sandbox_mode = Some(swarm_queue::SandboxMode::Off);
                    if cas {
                        options.branch = "trunk";
                        options.publish_policy = Some(PublishPolicy::FfClean);
                    } else {
                        options.sync_trunk = Some("trunk");
                    }
                    if checked {
                        fs::write(
                            &options.tasks[0],
                            "---\naccept: test ! -f outside.txt\n---\ndo the work\n",
                        )
                        .unwrap();
                    }
                })
                .unwrap();
            assert_eq!(green, !checked, "{name} cas={cas}");
            if !checked {
                git(&repo, &["reset", "--hard", &base]);
            }
        }
        let log = fixture.read(if cas {
            "checked/publish-reverify-1.log"
        } else {
            "checked/trunk-sync-test.log"
        });
        assert!(log.contains("gate cache hit"), "{log}");
        assert!(log.contains("ACCEPTANCE CHECK FAILED for agent-1"), "{log}");
        let branch = if cas { "trunk" } else { "checked" };
        let files = git(&repo, &["ls-tree", "--name-only", branch]);
        assert_eq!(files.contains("mine.txt"), !cas, "{files}");
        assert_eq!(files.contains("outside.txt"), cas, "{files}");
    }
}

#[test]
fn cas_replay_excludes_quarantined_checks_and_verifies_survivors() {
    let fixture = Fixture::new("accept-cas-quarantine");
    let repo = fixture.repo();
    let conflict = fixture.0.join("conflict.md");
    let survivor = fixture.0.join("survivor.md");
    fs::write(
        &conflict,
        "---\naccept: grep -q mine README.md\n---\nmake the conflicting edit\n",
    )
    .unwrap();
    fs::write(
        &survivor,
        "---\naccept: test -f good.txt\n---\nmake the disjoint edit\n",
    )
    .unwrap();
    let tasks = [conflict, survivor].map(|path| path.to_string_lossy().into_owned());
    let runner = [
        "sh".to_owned(),
        "-c".to_owned(),
        format!(
            "if test \"$SWARM_WORKER_ID\" = agent-1; then
                 echo mine > README.md
                 {}
             else
                 echo good > good.txt
             fi",
            move_trunk(&repo, "README.md", "outside")
        ),
    ];
    let dir = fixture.0.join("replay");
    let green = run_with_context(
        RunOptions {
            repo: &repo,
            branch: "trunk",
            directory: &dir,
            test: "true",
            tasks: &tasks,
            runner: &runner,
            publish_policy: Some(PublishPolicy::FfClean),
            sandbox_mode: Some(swarm_queue::SandboxMode::Off),
            ..RunOptions::default()
        },
        &RunContext::isolated(true),
    )
    .unwrap();
    assert!(!green);
    assert_eq!(git(&repo, &["show", "trunk:README.md"]), "outside");
    assert_eq!(git(&repo, &["show", "trunk:good.txt"]), "good");
    let log = fixture.read("replay/publish-reverify-1.log");
    assert!(log.contains("acceptance check for agent-2 passed"), "{log}");
    assert!(!log.contains("acceptance check for agent-1"), "{log}");
    assert!(fixture
        .read("replay/results.tsv")
        .contains("# task_final\tagent-1\tquarantined"));
}

#[test]
fn a_trunk_conflict_fails_the_run_and_keeps_the_landed_work() {
    let fixture = Fixture::new("conflict");
    let repo = fixture.repo();
    let base = git(&repo, &["rev-parse", "HEAD"]);
    let script = format!(
        "echo mine > README.md && {}",
        move_trunk(&repo, "README.md", "theirs")
    );
    let green = fixture
        .run("kept", &script, "true", |options| {
            options.sync_trunk = Some("trunk");
            options.sandbox_mode = Some(swarm_queue::SandboxMode::Off);
        })
        .unwrap();
    assert!(!green);
    assert_eq!(git(&repo, &["rev-parse", "kept~1"]), base);
    assert_eq!(git(&repo, &["show", "kept:README.md"]), "mine");
    assert!(fixture
        .read("kept/results.tsv")
        .contains("# trunk_sync_failed"));
}

#[test]
fn a_bad_trunk_spec_is_rejected_up_front() {
    let fixture = Fixture::new("spec");
    let error = fixture
        .run("bad", "true", "true", |options| {
            options.sync_trunk = Some("origin/..");
        })
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
    assert!(!fixture.0.join("bad").exists());
}

#[test]
fn run_flags_are_saved_beside_the_manifest() {
    let fixture = Fixture::new("flags");
    let (repo, directory) = (fixture.repo(), fixture.0.join("run"));
    let tasks = fixture.task("flags");
    let runner = ["sh".to_owned(), "-c".to_owned(), "echo x > x".to_owned()];
    let mut options = RunOptions::from(Run {
        repo: &repo,
        branch: "flagged",
        directory: &directory,
        test: "true",
        tasks: &tasks,
        runner: &runner,
        union: true,
        repair: true,
        protect: Some("tests"),
        land: false,
        timeout: Some(Duration::from_secs(61)),
        test_timeout: Some(Duration::from_secs(62)),
        jobs: Some(3),
        cold_gate: true,
    });
    options.gate_cache = true;
    options.sync_trunk = Some("trunk");
    options.gate_lanes = 2;
    let mut saved = options.saved_flags();
    assert!(run_with_options(options).unwrap());

    // The runtime records the flags itself, so an interrupted CLI loses none.
    assert_eq!(load_run_flags(&directory), Some(saved.clone()));
    saved.profile = Some("safe".to_owned());
    save_run_flags(&directory, &saved).unwrap();
    let loaded = load_run_flags(&directory).unwrap();
    assert_eq!(loaded, saved);
    assert_eq!(loaded.union_mode, "all");
    assert_eq!(loaded.sync_trunk.as_deref(), Some("trunk"));
    assert!(loaded.gate_cache && loaded.repair && loaded.cold_gate);
    assert_eq!(load_run_manifest(&directory).unwrap().branch, "flagged");
    assert!(directory.join("gate_cache/entries").is_dir());
}

/// Wait until the worker of `agent-1` has been spawned.
fn wait_for_worker(run_dir: &Path) {
    let started = Instant::now();
    while control::read_worker_pid(&run_dir.join("agent-1")).is_none() {
        assert!(started.elapsed() < Duration::from_secs(30), "no worker.pid");
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_killed_worker_is_recorded_as_killed() {
    let fixture = Fixture::new("kill");
    let run_dir = fixture.0.join("killed");
    let started = Instant::now();
    thread::scope(|scope| {
        let run = scope.spawn(|| fixture.run("killed", "sleep 40", "true", |_| {}));
        wait_for_worker(&run_dir);
        control::kill_worker(&run_dir, "agent-1").unwrap();
        assert!(!run.join().unwrap().unwrap());
    });
    assert!(started.elapsed() < Duration::from_secs(30));
    let results = fixture.read("killed/results.tsv");
    assert!(results.contains("agent-1\tkilled\t"), "{results}");
    assert!(!run_dir.join("agent-1/worker.pid").exists());
}

#[test]
fn a_requested_rescue_runs_without_hedging_enabled() {
    let fixture = Fixture::new("rescue");
    let run_dir = fixture.0.join("rescued");
    let script = "case \"$PWD\" in *-rescue/tree) cp .swarm/rescue-hint.txt hint.txt ;; \
                  *) sleep 40 ;; esac";
    let started = Instant::now();
    thread::scope(|scope| {
        let run = scope.spawn(|| fixture.run("rescued", script, "true", |_| {}));
        wait_for_worker(&run_dir);
        control::request_rescue(&run_dir, "agent-1", Some("try the other way")).unwrap();
        assert!(run.join().unwrap().unwrap());
    });
    assert!(started.elapsed() < Duration::from_secs(30));
    assert_eq!(
        git(&fixture.repo(), &["show", "rescued:hint.txt"]),
        "try the other way"
    );
    assert!(fixture
        .read("rescued/summary.json")
        .contains("\"hedges\": 1,"));
}
