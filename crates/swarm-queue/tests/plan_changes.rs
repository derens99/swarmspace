use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use swarm_queue::lifecycle::{load_resume_tasks, load_run_manifest, pending_tasks_for_resume};
use swarm_queue::process::git_command;
use swarm_queue::replan::{
    AcceptedProposal, Action, ApplyOutcome, Decision, PlanCoordinator, PlanRequester, Proposal,
    ProposalKind,
};
use swarm_queue::{
    resume_with_context, run_with_context, Run, RunContext, RunOptions, SandboxMode,
};

const RUNNER: &str = r#"
set -eu
root=$1
prompt=$(cat)
case "$prompt" in
    *'# parent'*) task=parent ;;
    *'# setup'*) task=setup ;;
    *'# follow'*) task=follow ;;
    *'# other'*) task=other ;;
    *'# rival'*) task=rival ;;
    *) exit 2 ;;
esac
printf '%s %s\n' "$task" "$$" >> "$root/trace"
if [ -f "$root/compete" ] && { [ "$task" = parent ] || [ "$task" = rival ]; }; then
    touch "$root/ready-$task"
    while [ ! -f "$root/ready-parent" ] || [ ! -f "$root/ready-rival" ]; do sleep 0.05; done
    if [ "$task" = parent ]; then
        while [ ! -f "$root/rival-requested" ]; do sleep 0.05; done
    fi
fi
case "$task" in
    parent)
        if [ -f "$root/report-cost" ]; then
            printf '%s\n' '{"total_cost_usd":0.60}'
        fi
        if [ -f .swarm/rescue.patch ]; then
            test -f setup.done
            test ! -f parent.partial
            git apply --3way .swarm/rescue.patch
            test "$(cat parent.partial)" = 'saved before parking'
            test ! -f "$root/fail-parent-restart"
        else
            printf 'saved before parking\n' > parent.partial
            if [ -f "$root/park" ]; then
                sleep 30 &
                exit 0
            fi
            rm parent.partial
        fi
        touch parent.done
        ;;
    setup)
        test ! -f parent.partial
        if [ -f "$root/fail-setup" ]; then
            touch poison
        fi
        touch setup.done
        ;;
    follow) test -f parent.done; touch follow.done ;;
    other) touch other.done ;;
    rival) touch rival.done ;;
esac
"#;

const GATE: &str = "test ! -f poison && { test ! -f parent.partial || { test -f setup.done && test -f parent.done; }; }";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "swarm-plan-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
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

fn child(test: &str, root: &Path, phase: &str) -> Output {
    Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &format!("plan_changes::{test}"), "--nocapture"])
        .env("SWARM_HOME", root.join("home"))
        .env("SWARM_PLAN_TEST_ROOT", root)
        .env("SWARM_PLAN_TEST_PHASE", phase)
        .output()
        .unwrap()
}

fn isolated(test: &str, work: impl FnOnce(&Path, &str)) {
    if let Some(root) = std::env::var_os("SWARM_PLAN_TEST_ROOT") {
        work(
            Path::new(&root),
            &std::env::var("SWARM_PLAN_TEST_PHASE").unwrap(),
        );
    } else {
        let root = Scratch::new();
        let output = child(test, &root.0, "verify");
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

struct Fixture {
    root: PathBuf,
    repo: PathBuf,
    tasks: Vec<String>,
    runner: Vec<String>,
}

impl Fixture {
    fn new(root: &Path, names: &[&str]) -> Self {
        fs::create_dir_all(root).unwrap();
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "fixture@example.test"]);
        git(&repo, &["config", "user.name", "Fixture"]);
        git(&repo, &["commit", "-qm", "base", "--allow-empty"]);
        let tasks = names
            .iter()
            .map(|name| {
                let path = root.join(format!("{name}.md"));
                fs::write(&path, format!("# {name}\n")).unwrap();
                path.to_string_lossy().into_owned()
            })
            .collect();
        let script = root.join("runner.sh");
        fs::write(&script, RUNNER).unwrap();
        Self {
            root: root.to_owned(),
            repo,
            tasks,
            runner: vec![
                "sh".into(),
                script.to_string_lossy().into_owned(),
                root.to_string_lossy().into_owned(),
            ],
        }
    }

    fn open(root: &Path) -> Self {
        Self {
            root: root.to_owned(),
            repo: root.join("repo"),
            tasks: vec![root.join("parent.md").to_string_lossy().into_owned()],
            runner: vec![
                "sh".into(),
                root.join("runner.sh").to_string_lossy().into_owned(),
                root.to_string_lossy().into_owned(),
            ],
        }
    }

    fn options<'a>(&'a self, dir: &'a Path, branch: &'a str, jobs: usize) -> RunOptions<'a> {
        let mut options = RunOptions::from(Run {
            repo: &self.repo,
            branch,
            directory: dir,
            test: GATE,
            tasks: &self.tasks,
            runner: &self.runner,
            jobs: Some(jobs),
            timeout: Some(Duration::from_secs(20)),
            test_timeout: Some(Duration::from_secs(10)),
            union: false,
            repair: false,
            protect: None,
            land: false,
            cold_gate: false,
        });
        options.use_slots = false;
        options.use_broker = false;
        options.use_governor = false;
        options.sandbox_mode = Some(SandboxMode::Off);
        options.assist.max_spawn = 1;
        options
    }

    fn trace(&self) -> Vec<String> {
        fs::read_to_string(self.root.join("trace"))
            .unwrap()
            .lines()
            .map(|line| {
                let (name, pid) = line.split_once(' ').unwrap();
                assert!(
                    !swarm_workspace::group_running(pid.parse().unwrap()),
                    "orphan runner {pid} for {name}"
                );
                name.to_owned()
            })
            .collect()
    }

    fn tree(&self, branch: &str) -> String {
        git(&self.repo, &["ls-tree", "--name-only", branch])
    }
}

fn git(repo: &Path, args: &[&str]) -> String {
    let output = git_command(repo).args(args).output().unwrap();
    assert!(output.status.success(), "{args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap()
}

type Outcomes = Arc<Mutex<Vec<(String, ApplyOutcome)>>>;

struct Hook<F> {
    request: F,
    outcomes: Outcomes,
    after: fn(&ApplyOutcome),
}

impl<F: Fn(PlanRequester<'_>) -> Option<AcceptedProposal> + Send + Sync> PlanCoordinator
    for Hook<F>
{
    fn proposal(&self, requester: PlanRequester<'_>) -> Option<AcceptedProposal> {
        (self.request)(requester)
    }

    fn resolved(&self, id: &str, outcome: ApplyOutcome) {
        (self.after)(&outcome);
        self.outcomes.lock().unwrap().push((id.to_owned(), outcome));
    }
}

fn coordinator(
    request: impl Fn(PlanRequester<'_>) -> Option<AcceptedProposal> + Send + Sync + 'static,
) -> (RunContext, Outcomes) {
    let outcomes = Outcomes::default();
    let ctx = RunContext::isolated(false).with_plan_coordinator(Hook {
        request,
        outcomes: Arc::clone(&outcomes),
        after: |_| {},
    });
    (ctx, outcomes)
}

fn proposal(
    id: &str,
    revision: u64,
    kind: ProposalKind,
    name: &str,
    deps: &[&str],
) -> AcceptedProposal {
    let (action, blocking) = match kind {
        ProposalKind::Prerequisite => (Action::AddPrerequisite, true),
        ProposalKind::FollowUp => (Action::AddFollowUp, false),
        ProposalKind::ExistingDependency => (Action::AddDependency, true),
        ProposalKind::Absorb => unreachable!(),
    };
    AcceptedProposal {
        operation_id: id.to_owned(),
        proposal: Proposal {
            kind,
            name: name.to_owned(),
            reason: "Complete the assigned fixture work".into(),
            paths: vec![format!("{name}.done")],
            depends_on: deps.iter().map(|name| (*name).to_owned()).collect(),
            blocking,
            revision,
            overrides: BTreeSet::new(),
        },
        decision: Decision {
            action,
            reason: "authorized fixture request".into(),
            stable_key: None,
        },
    }
}

#[test]
fn one_slot_can_finish_discovered_prerequisite() {
    isolated("one_slot_can_finish_discovered_prerequisite", |root, _| {
        let fixture = Fixture::new(&root.join("prerequisite"), &["parent"]);
        fs::write(fixture.root.join("park"), "").unwrap();
        let run = fixture.root.join("run");
        let (ctx, outcomes) = coordinator(|r| {
            (r.name == "parent")
                .then(|| proposal("setup-1", 0, ProposalKind::Prerequisite, "setup", &[]))
        });
        assert!(run_with_context(fixture.options(&run, "work", 1), &ctx).unwrap());
        assert_eq!(fixture.trace(), ["parent", "setup", "parent"]);
        assert_eq!(
            fixture.tree("work"),
            "parent.done\nparent.partial\nsetup.done\n"
        );
        assert_eq!(
            *outcomes.lock().unwrap(),
            [
                ("setup-1".into(), ApplyOutcome::Committed { revision: 1 }),
                (
                    "setup-1".into(),
                    ApplyOutcome::AlreadyCommitted { revision: 1 }
                ),
            ]
        );

        let fixture = Fixture::new(&root.join("follow-up"), &["parent"]);
        let run = fixture.root.join("run");
        let (ctx, outcomes) = coordinator(|r| {
            (r.name == "parent").then(|| {
                proposal(
                    "follow-1",
                    r.revision,
                    ProposalKind::FollowUp,
                    "follow",
                    &["parent"],
                )
            })
        });
        assert!(run_with_context(fixture.options(&run, "work", 1), &ctx).unwrap());
        assert_eq!(fixture.trace(), ["parent", "follow"]);
        assert_eq!(fixture.tree("work"), "follow.done\nparent.done\n");
        assert_eq!(outcomes.lock().unwrap().len(), 1);

        let fixture = Fixture::new(&root.join("existing"), &["parent", "setup"]);
        fs::write(fixture.root.join("park"), "").unwrap();
        let run = fixture.root.join("run");
        let (ctx, outcomes) = coordinator(|r| {
            (r.name == "parent" && !r.restarted).then(|| {
                proposal(
                    "existing-1",
                    r.revision,
                    ProposalKind::ExistingDependency,
                    "setup",
                    &[],
                )
            })
        });
        let mut options = fixture.options(&run, "work", 1);
        options.assist.max_spawn = 0;
        assert!(run_with_context(options, &ctx).unwrap());
        assert_eq!(fixture.trace(), ["parent", "setup", "parent"]);
        assert_eq!(
            outcomes.lock().unwrap()[0].1,
            ApplyOutcome::Committed { revision: 1 }
        );
        assert!(!run.join("spawned").exists());
    });
}

#[test]
fn replay_never_spawns_twice() {
    const NAME: &str = "replay_never_spawns_twice";
    isolated(NAME, |root, phase| {
        if phase != "verify" {
            let fixture = Fixture::open(root);
            let dir = root.join("initial");
            let manifest = dir.join("run-manifest.tsv");
            let backup = dir.join("saved-manifest.tsv");
            let interrupt = phase == "before-commit";
            let (manifest_path, preserved) = (manifest.clone(), backup.clone());
            let ctx = RunContext::isolated(false).with_plan_coordinator(Hook {
                request: move |r: PlanRequester<'_>| {
                    assert_eq!(r.name, "parent");
                    if interrupt {
                        fs::rename(&manifest_path, &preserved).unwrap();
                        fs::create_dir(&manifest_path).unwrap();
                    }
                    Some(proposal(
                        "durable-id",
                        r.revision,
                        ProposalKind::Prerequisite,
                        "setup",
                        &[],
                    ))
                },
                outcomes: Outcomes::default(),
                after: |outcome| match outcome {
                    ApplyOutcome::Committed { revision: 1 } => process::exit(71),
                    ApplyOutcome::Refused(reason) if reason.contains("could not commit") => {
                        process::exit(72)
                    }
                    other => panic!("{other:?}"),
                },
            });
            run_with_context(fixture.options(&dir, "initial", 1), &ctx).unwrap();
            panic!("crash point was not reached");
        }

        for (phase, code) in [("before-commit", 72), ("after-commit", 71)] {
            let fixture = Fixture::new(&root.join(phase), &["parent"]);
            fs::write(fixture.root.join("park"), "").unwrap();
            let output = child(NAME, &fixture.root, phase);
            assert_eq!(
                output.status.code(),
                Some(code),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let run = fixture.root.join("initial");
            let committed = phase == "after-commit";
            assert!(run.join("plan-changes/1.tsv").is_file());
            assert!(run.join("plan-changes/1.patch").is_file());
            assert!(run.join("spawned/task-1.md").is_file());
            assert_eq!(
                git(
                    &run.join("objects.git"),
                    &["show", "refs/swarm/plan-drafts/agent-1:parent.partial"]
                ),
                "saved before parking\n"
            );
            assert_eq!(fixture.trace(), ["parent"]);
            if !committed {
                fs::remove_dir(run.join("run-manifest.tsv")).unwrap();
                fs::rename(run.join("saved-manifest.tsv"), run.join("run-manifest.tsv")).unwrap();
                fs::remove_file(fixture.root.join("park")).unwrap();
            }
            let manifest = load_run_manifest(&run).unwrap();
            let pending = pending_tasks_for_resume(&run, &manifest).unwrap();
            assert_eq!(pending.len(), if committed { 2 } else { 1 });
            let tasks = load_resume_tasks(&run, &manifest).unwrap();
            let resume = fixture.root.join("resume");
            if committed {
                fs::write(fixture.root.join("fail-parent-restart"), "").unwrap();
            }
            let (ctx, outcomes) = coordinator(move |r| {
                (committed && r.name == "parent")
                    .then(|| proposal("durable-id", 0, ProposalKind::Prerequisite, "setup", &[]))
            });
            assert_eq!(
                resume_with_context(
                    fixture.options(&resume, "work", 1),
                    &run,
                    &manifest,
                    &tasks,
                    &ctx,
                )
                .unwrap(),
                !committed
            );
            let finished = if committed {
                assert_eq!(fixture.trace(), ["parent", "setup", "parent"]);
                assert_eq!(fixture.tree("work"), "setup.done\n");
                fs::remove_file(fixture.root.join("fail-parent-restart")).unwrap();
                let manifest = load_run_manifest(&resume).unwrap();
                let tasks = load_resume_tasks(&resume, &manifest).unwrap();
                let retry = fixture.root.join("retry");
                assert!(resume_with_context(
                    fixture.options(&retry, "retry", 1),
                    &resume,
                    &manifest,
                    &tasks,
                    &ctx,
                )
                .unwrap());
                retry
            } else {
                resume
            };
            let saw = outcomes.lock().unwrap();
            if committed {
                assert_eq!(
                    &*saw,
                    &[
                        (
                            "durable-id".into(),
                            ApplyOutcome::AlreadyCommitted { revision: 1 }
                        ),
                        (
                            "durable-id".into(),
                            ApplyOutcome::AlreadyCommitted { revision: 1 }
                        ),
                    ]
                );
                assert_eq!(fixture.trace(), ["parent", "setup", "parent", "parent"]);
                assert_eq!(
                    fixture.tree("retry"),
                    "parent.done\nparent.partial\nsetup.done\n"
                );
            } else {
                assert!(saw.is_empty());
                assert_eq!(fixture.trace(), ["parent", "parent"]);
                assert_eq!(fixture.tree("work"), "parent.done\n");
            }
            let manifest = load_run_manifest(&finished).unwrap();
            let tasks = load_resume_tasks(&finished, &manifest).unwrap();
            assert!(!tasks.has_pending());
            let again = fixture.root.join("again");
            assert!(resume_with_context(
                fixture.options(&again, "again", 1),
                &finished,
                &manifest,
                &tasks,
                &ctx
            )
            .unwrap());
            assert!(!again.exists());
        }
    });
}

#[test]
fn rejected_change_preserves_plan() {
    isolated("rejected_change_preserves_plan", |root, _| {
        for (mode, refusal) in [
            ("cycle", "cycle"),
            ("patch", "could not save"),
            ("stale", "stale proposal"),
        ] {
            let fixture = Fixture::new(&root.join(mode), &["parent", "other"]);
            fs::write(fixture.root.join("park"), "").unwrap();
            let run = fixture.root.join("run");
            let patch_path = run.join("plan-changes/1.patch");
            let (ctx, outcomes) = coordinator(move |r| {
                if r.name != "parent" {
                    assert_eq!(r.revision, 0);
                    return None;
                }
                if mode == "patch" {
                    fs::create_dir_all(&patch_path).unwrap();
                }
                let deps = if mode == "cycle" {
                    &["parent"][..]
                } else {
                    &[]
                };
                let revision = if mode == "stale" { 1 } else { r.revision };
                Some(proposal(
                    mode,
                    revision,
                    ProposalKind::Prerequisite,
                    "setup",
                    deps,
                ))
            });
            assert!(!run_with_context(fixture.options(&run, "work", 1), &ctx).unwrap());
            assert!(
                matches!(&outcomes.lock().unwrap()[0].1, ApplyOutcome::Refused(reason) if reason.contains(refusal))
            );
            assert_eq!(fixture.trace(), ["parent", "other"]);
            assert_eq!(fixture.tree("work"), "other.done\n");
            if mode == "patch" {
                assert_eq!(
                    git(
                        &run.join("objects.git"),
                        &["show", "refs/swarm/plan-drafts/agent-1:parent.partial"]
                    ),
                    "saved before parking\n"
                );
            }
            let manifest = load_run_manifest(&run).unwrap();
            assert_eq!(
                pending_tasks_for_resume(&run, &manifest).unwrap(),
                [fixture.tasks[0].as_str()]
            );
        }

        let fixture = Fixture::new(&root.join("last-slot"), &["parent", "rival"]);
        fs::write(fixture.root.join("park"), "").unwrap();
        fs::write(fixture.root.join("fail-setup"), "").unwrap();
        let run = fixture.root.join("run");
        let (ctx, outcomes) = coordinator(|r| match r.name {
            "parent" => Some(proposal(
                "setup",
                r.revision,
                ProposalKind::Prerequisite,
                "setup",
                &[],
            )),
            "rival" => Some(proposal(
                "follow",
                r.revision,
                ProposalKind::FollowUp,
                "follow",
                &["parent"],
            )),
            _ => None,
        });
        assert!(!run_with_context(fixture.options(&run, "work", 1), &ctx).unwrap());
        let saw = outcomes.lock().unwrap();
        assert_eq!(saw[0].1, ApplyOutcome::Committed { revision: 1 });
        assert!(
            matches!(&saw[1].1, ApplyOutcome::Refused(reason) if reason.contains("slots are exhausted"))
        );
        assert_eq!(fixture.trace(), ["parent", "rival", "setup"]);
        assert_eq!(fixture.tree("work"), "rival.done\n");
        let results = fs::read_to_string(run.join("results.tsv")).unwrap();
        assert!(results
            .lines()
            .any(|line| line.starts_with("agent-1\t") && line.contains("dependency_failed")));

        let fixture = Fixture::new(&root.join("competing"), &["parent", "rival"]);
        fs::write(fixture.root.join("compete"), "").unwrap();
        let run = fixture.root.join("run");
        let rival_requested = fixture.root.join("rival-requested");
        let (ctx, outcomes) = coordinator(move |r| {
            if r.name == "rival" {
                fs::write(&rival_requested, "").unwrap();
            }
            matches!(r.name, "parent" | "rival").then(|| {
                proposal(
                    r.name,
                    0,
                    ProposalKind::FollowUp,
                    "follow",
                    &["parent", "rival"],
                )
            })
        });
        assert!(run_with_context(fixture.options(&run, "work", 2), &ctx).unwrap());
        let saw = outcomes.lock().unwrap();
        assert_eq!(saw.len(), 2);
        assert_eq!(saw[0].0, "rival");
        assert_eq!(saw[0].1, ApplyOutcome::Committed { revision: 1 });
        assert_eq!(saw[1].0, "parent");
        assert!(
            matches!(&saw[1].1, ApplyOutcome::Refused(reason) if reason.contains("stale proposal"))
        );
        let operation = fs::read_to_string(run.join("plan-changes/1.tsv")).unwrap();
        assert!(operation.lines().any(|line| line == "task\t2\tfollow\t0,1"));
        let mut traces = fixture.trace();
        assert_eq!(traces.pop().as_deref(), Some("follow"));
        traces.sort_unstable();
        assert_eq!(traces, ["parent", "rival"]);

        let fixture = Fixture::new(&root.join("cost"), &["parent"]);
        fs::write(fixture.root.join("park"), "").unwrap();
        fs::write(fixture.root.join("report-cost"), "").unwrap();
        let run = fixture.root.join("run");
        let (ctx, outcomes) = coordinator(|r| {
            (r.name == "parent" && !r.restarted).then(|| {
                proposal(
                    "cost-setup",
                    r.revision,
                    ProposalKind::Prerequisite,
                    "setup",
                    &[],
                )
            })
        });
        let mut options = fixture.options(&run, "work", 1);
        options.max_cost_usd = Some(1.0);
        assert!(!run_with_context(options, &ctx).unwrap());
        assert_eq!(
            outcomes.lock().unwrap()[0].1,
            ApplyOutcome::Committed { revision: 1 }
        );
        assert_eq!(fixture.trace(), ["parent", "setup", "parent"]);
        assert_eq!(fixture.tree("work"), "setup.done\n");

        let fixture = Fixture::new(&root.join("restart-limit"), &["parent"]);
        fs::write(fixture.root.join("park"), "").unwrap();
        let run = fixture.root.join("run");
        let (ctx, outcomes) = coordinator(|r| {
            (r.name == "parent").then(|| {
                let name = if r.restarted { "follow" } else { "setup" };
                proposal(name, r.revision, ProposalKind::Prerequisite, name, &[])
            })
        });
        let mut options = fixture.options(&run, "work", 1);
        options.assist.max_spawn = 2;
        assert!(!run_with_context(options, &ctx).unwrap());
        let saw = outcomes.lock().unwrap();
        assert_eq!(saw[0].1, ApplyOutcome::Committed { revision: 1 });
        assert!(
            matches!(&saw[1].1, ApplyOutcome::Refused(reason) if reason.contains("one restart"))
        );
        assert_eq!(fixture.trace(), ["parent", "setup", "parent"]);
        assert_eq!(fixture.tree("work"), "setup.done\n");
    });
}
