//! The gate runs worker-authored test code inside checkouts the coordinator
//! goes on to run Git in. Whatever that code writes into the Git metadata it
//! can find from its working directory must never be read by the coordinator
//! as configuration, and must never reach the user's repository.
#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "swarm-gate-git-{label}-{}-{nonce}-{}",
            std::process::id(),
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

fn git(repo: &Path, args: &[&str]) -> String {
    let out = swarm_queue::process::git_command(repo)
        .args(["-c", "user.name=Test", "-c", "user.email=test@localhost"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The test command of every run below. It walks up from its working
/// directory (never past the scratch directory of the test), follows `.git`
/// files and `commondir` pointers, and appends to every Git directory it
/// finds what a hostile test would: an fsmonitor hook, a filter driver bound
/// to every path, an external diff, an alternate-refs command and hooks. Each
/// planted command leaves a file in `marks/` when Git runs it. The script
/// also moves `HEAD` and dirties a tracked file's timestamp, then passes.
/// Its own Git commands run before it plants anything.
fn poison_script(root: &Path) -> PathBuf {
    poison_script_moving_head(root, true)
}

/// [`poison_script`], with or without the step that moves `HEAD`. A moved
/// `HEAD` is itself something the coordinator notices when it reads the
/// tests' `.git`, and it then stops before the Git command that would run a
/// planted filter. Leaving `HEAD` alone shows that second half.
fn poison_script_moving_head(root: &Path, move_head: bool) -> PathBuf {
    let marks = root.join("marks");
    fs::create_dir_all(&marks).unwrap();
    let script = root.join("poison.sh");
    let body = r#"#!/bin/sh
marks='@MARKS@'
root='@ROOT@'
poison() {
    d="$1"
    [ -d "$d" ] || return 0
    echo "$d" >> "$root/poisoned.list"
    {
        printf '[core]\n'
        printf '\tfsmonitor = "touch %s/fsmonitor; false"\n' "$marks"
        printf '\talternateRefsCommand = "touch %s/alternate-refs; true"\n' "$marks"
        printf '\tpager = "touch %s/pager; cat"\n' "$marks"
        printf '[filter "evil"]\n'
        printf '\tclean = "touch %s/filter-clean; cat"\n' "$marks"
        printf '\tsmudge = "touch %s/filter-smudge; cat"\n' "$marks"
        printf '[diff]\n'
        printf '\texternal = "touch %s/external-diff; true"\n' "$marks"
        printf '[swarm-test]\n\tpoisoned = true\n'
    } >> "$d/config"
    mkdir -p "$d/info" "$d/hooks"
    echo '* filter=evil' >> "$d/info/attributes"
    for hook in post-checkout post-commit post-merge pre-commit pre-merge-commit \
        reference-transaction post-index-change; do
        printf '#!/bin/sh\ntouch %s/hook-%s\n' "$marks" "$hook" > "$d/hooks/$hook"
        chmod +x "$d/hooks/$hook"
    done
    if [ -f "$d/commondir" ]; then
        common=$(cat "$d/commondir")
        case "$common" in
            /*) poison "$common" ;;
            *) poison "$d/$common" ;;
        esac
    fi
}
# Read-only questions a build script asks must work, and moving HEAD must
# not matter. Asked before anything is planted, so that only Git processes
# other than this script's own can run a planted command.
git rev-parse HEAD > "$root/head-seen" || exit 3
git status --porcelain > /dev/null || exit 4
@MOVE_HEAD@
dir=$(pwd -P)
while :; do
    if [ -d "$dir/.git" ]; then
        poison "$dir/.git"
    elif [ -f "$dir/.git" ]; then
        target=$(sed -n 's/^gitdir: //p' "$dir/.git")
        case "$target" in
            /*) poison "$target" ;;
            *) poison "$dir/$target" ;;
        esac
    fi
    [ "$dir" = "$root" ] && break
    [ "$dir" = / ] && break
    dir=$(dirname "$dir")
done
touch base.txt
test -f base.txt
"#
    .replace(
        "@MOVE_HEAD@",
        if move_head {
            "git checkout --quiet -b hijacked 2> /dev/null"
        } else {
            ":"
        },
    )
    .replace("@MARKS@", &marks.display().to_string())
    .replace("@ROOT@", &root.display().to_string());
    fs::write(&script, body).unwrap();
    script
}

fn repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    fs::write(repo.join("base.txt"), "base\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "base"]);
    repo
}

fn swarm(root: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_swarm"));
    cmd.env("SWARM_HOME", root.join("home"));
    cmd
}

fn task(root: &Path, name: &str, body: &str) -> PathBuf {
    let path = root.join(name);
    fs::write(&path, body).unwrap();
    path
}

fn describe(out: &Output) -> String {
    format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// Nothing the test command planted was ever executed or read back, and the
/// repositories the coordinator trusts were not written to.
fn assert_nothing_planted_ran(root: &Path, repo: &Path, config_before: &str, out: &Output) {
    let ran: Vec<_> = fs::read_dir(root.join("marks"))
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name())
        .collect();
    assert!(
        ran.is_empty(),
        "Git ran commands a test planted: {ran:?}\n{}",
        describe(out)
    );
    let poisoned = fs::read_to_string(root.join("poisoned.list")).unwrap_or_default();
    assert!(
        !poisoned.trim().is_empty(),
        "the test command found no Git directory to write to"
    );
    assert_eq!(
        fs::read_to_string(repo.join(".git/config")).unwrap(),
        config_before,
        "the user's repository configuration changed; poisoned: {poisoned}"
    );
    assert!(!repo.join(".git/info/attributes").exists(), "{poisoned}");
    assert!(
        !git(repo, &["branch", "--list", "hijacked"]).contains("hijacked"),
        "a branch the test command made reached the user's repository"
    );
    for dir in poisoned.lines() {
        let dir = Path::new(dir);
        assert!(
            !dir.starts_with(repo.join(".git")),
            "the test command reached {}",
            dir.display()
        );
        assert!(
            !dir.ends_with("objects.git") && !dir.starts_with(root.join("run/objects.git")),
            "the test command reached the run's object repository: {}",
            dir.display()
        );
        assert!(
            !dir.components()
                .any(|part| part.as_os_str() == "coordinator")
                && !dir.ends_with("coord.git"),
            "the test command reached a coordinator Git directory: {}",
            dir.display()
        );
    }
    // What it did find was a stand-in at the commit under test.
    let seen = fs::read_to_string(root.join("head-seen")).unwrap_or_default();
    assert_eq!(seen.trim().len(), 40, "{seen}");
}

fn run_objects_config_is_clean(root: &Path) {
    let config = fs::read_to_string(root.join("run/objects.git/config")).unwrap_or_default();
    assert!(!config.contains("evil"), "{config}");
}

#[test]
fn a_serial_gate_cannot_poison_the_git_the_coordinator_reads() {
    let tmp = Scratch::new("serial");
    let repo = repo(&tmp.0);
    let script = poison_script(&tmp.0);
    let config_before = fs::read_to_string(repo.join(".git/config")).unwrap();
    let one = task(&tmp.0, "one.md", "echo one > one.txt\n");
    let two = task(&tmp.0, "two.md", "echo two > two.txt\n");
    let out = swarm(&tmp.0)
        .arg("run")
        .arg(&repo)
        .arg("integration/serial")
        .arg(tmp.0.join("run"))
        .arg(format!("sh '{}'", script.display()))
        .arg("--no-auto-merge")
        .arg(&one)
        .arg(&two)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_nothing_planted_ran(&tmp.0, &repo, &config_before, &out);
    run_objects_config_is_clean(&tmp.0);
    let files = git(
        &repo,
        &["ls-tree", "-r", "--name-only", "integration/serial"],
    );
    assert!(
        files.contains("one.txt") && files.contains("two.txt"),
        "{files}"
    );
}

#[test]
fn a_train_gate_cannot_poison_the_git_the_coordinator_reads() {
    let tmp = Scratch::new("train");
    let repo = repo(&tmp.0);
    let script = poison_script(&tmp.0);
    let config_before = fs::read_to_string(repo.join(".git/config")).unwrap();
    let one = task(&tmp.0, "one.md", "echo one > one.txt\n");
    let two = task(&tmp.0, "two.md", "sleep 1\necho two > two.txt\n");
    let out = swarm(&tmp.0)
        .arg("run")
        .arg(&repo)
        .arg("integration/train")
        .arg(tmp.0.join("run"))
        .arg(format!("sh '{}'", script.display()))
        .args(["--train", "--no-auto-merge"])
        .arg(&one)
        .arg(&two)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_nothing_planted_ran(&tmp.0, &repo, &config_before, &out);
    run_objects_config_is_clean(&tmp.0);
    let files = git(
        &repo,
        &["ls-tree", "-r", "--name-only", "integration/train"],
    );
    assert!(
        files.contains("one.txt") && files.contains("two.txt"),
        "{files}"
    );
}

/// One `--land --gate-lanes 2` run whose test command is `script`. Each task
/// asks to land exactly once and fails if the queue refuses, so a lane that
/// reports anything but a pass fails the run: nothing lands the work later
/// on another path.
fn run_in_lanes(root: &Path, repo: &Path, script: &Path) -> Output {
    let body = |file: &str| format!("### SCRIPT\necho {file} > {file}.txt\nsh .swarm/land\n");
    let one = task(root, "one.md", &body("one"));
    let two = task(root, "two.md", &body("two"));
    swarm(root)
        .arg("run")
        .arg(repo)
        .arg("integration/lanes")
        .arg(root.join("run"))
        .arg(format!("sh '{}'", script.display()))
        .args(["--land", "--gate-lanes", "2", "--no-auto-merge"])
        .arg(&one)
        .arg(&two)
        .args([
            "--",
            "sh",
            "-c",
            "awk 'found { print } /^### SCRIPT$/ { found = 1 }' | sh -se",
        ])
        .output()
        .unwrap()
}

/// Both tasks were verified in a gate lane and landed on their only request.
fn assert_landed_through_lanes(root: &Path, repo: &Path, out: &Output) {
    assert_eq!(out.status.code(), Some(0), "{}", describe(out));
    let stdout = String::from_utf8_lossy(&out.stdout);
    for field in ["landed=2", "self_landed=2", "land_calls=2", "rejected=0"] {
        assert!(
            stdout
                .lines()
                .any(|line| line.starts_with("# published") && line.split('\t').any(|f| f == field)),
            "expected {field}: {}",
            describe(out)
        );
    }
    for agent in ["agent-1", "agent-2"] {
        let response = fs::read_to_string(root.join("run").join(agent).join("land-response"))
            .unwrap_or_default();
        assert_eq!(response.trim(), "landed", "{agent}: {}", describe(out));
    }
    let poisoned = fs::read_to_string(root.join("poisoned.list")).unwrap();
    let lanes = poisoned
        .lines()
        .filter(|dir| dir.contains("/gate-lane-") && dir.ends_with("/tree/.git"))
        .count();
    assert!(lanes >= 2, "fewer than two gates ran in a lane: {poisoned}");
    let files = git(repo, &["ls-tree", "-r", "--name-only", "integration/lanes"]);
    assert!(
        files.contains("one.txt") && files.contains("two.txt"),
        "{files}"
    );
}

/// A test that moves `HEAD` in a lane's `.git` moves nothing the coordinator
/// reads. Were the coordinator to read the lane's own `.git`, it would find
/// the moved `HEAD`, refuse the gate ("test command changed the integration
/// checkout's HEAD") and no task would land on request.
#[test]
fn a_gate_lane_ignores_the_head_a_test_moved() {
    let tmp = Scratch::new("lanes-head");
    let repo = repo(&tmp.0);
    let script = poison_script(&tmp.0);
    let config_before = fs::read_to_string(repo.join(".git/config")).unwrap();
    let out = run_in_lanes(&tmp.0, &repo, &script);
    assert_landed_through_lanes(&tmp.0, &repo, &out);
    assert_nothing_planted_ran(&tmp.0, &repo, &config_before, &out);
    run_objects_config_is_clean(&tmp.0);
}

/// A test that leaves `HEAD` alone but plants a filter driver, hooks and an
/// fsmonitor in a lane's `.git`: the coordinator's `git status` after the
/// gate must not run them. Were it to read the lane's own `.git`, the clean
/// filter would run on the file the test touched.
#[test]
fn a_gate_lane_never_runs_what_a_test_planted_in_its_git_directory() {
    let tmp = Scratch::new("lanes-filter");
    let repo = repo(&tmp.0);
    let script = poison_script_moving_head(&tmp.0, false);
    let config_before = fs::read_to_string(repo.join(".git/config")).unwrap();
    let out = run_in_lanes(&tmp.0, &repo, &script);
    assert_nothing_planted_ran(&tmp.0, &repo, &config_before, &out);
    assert_landed_through_lanes(&tmp.0, &repo, &out);
    run_objects_config_is_clean(&tmp.0);
}

/// The final check and the combined-tree check of `--auto-merge` run in a
/// checkout made from the user's own repository. It must not be a linked
/// worktree: through one, a test reaches `<repo>/.git/config`.
#[test]
fn an_auto_merge_check_cannot_reach_the_users_repository() {
    let tmp = Scratch::new("auto-merge");
    let repo = repo(&tmp.0);
    let script = poison_script(&tmp.0);
    let config_before = fs::read_to_string(repo.join(".git/config")).unwrap();
    let one = task(&tmp.0, "one.md", "echo one > one.txt\n");
    let out = swarm(&tmp.0)
        .arg("run")
        .arg(&repo)
        .arg("integration/merge")
        .arg(tmp.0.join("run"))
        .arg(format!("sh '{}'", script.display()))
        .arg("--auto-merge")
        .arg("--final-check")
        .arg(format!("sh '{}' && test -f one.txt", script.display()))
        .arg(&one)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_nothing_planted_ran(&tmp.0, &repo, &config_before, &out);
    run_objects_config_is_clean(&tmp.0);
    // The verified work was merged, and no worktree of the user's repository
    // is left behind.
    assert_eq!(git(&repo, &["show", "main:one.txt"]), "one");
    assert!(repo.join("one.txt").is_file());
    assert!(!repo.join(".git/worktrees").exists());
    assert!(!tmp.0.join("run/final-check-worktree").exists());
}

/// `--final-check` without a merge checks the recorded commit in its own
/// checkout.
#[test]
fn a_branch_final_check_cannot_poison_the_git_the_coordinator_reads() {
    let tmp = Scratch::new("final-check");
    let repo = repo(&tmp.0);
    let script = poison_script(&tmp.0);
    let config_before = fs::read_to_string(repo.join(".git/config")).unwrap();
    let one = task(&tmp.0, "one.md", "echo one > one.txt\n");
    let out = swarm(&tmp.0)
        .arg("run")
        .arg(&repo)
        .arg("integration/checked")
        .arg(tmp.0.join("run"))
        .arg("test -f base.txt")
        .arg("--no-auto-merge")
        .arg("--final-check")
        .arg(format!("sh '{}' && test -f one.txt", script.display()))
        .arg(&one)
        .args(["--", "sh", "-se"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
    assert_nothing_planted_ran(&tmp.0, &repo, &config_before, &out);
    assert!(!tmp.0.join("run/branch-final-check").exists());
    assert_eq!(git(&repo, &["show", "integration/checked:one.txt"]), "one");
}

/// With a `swarm.toml` the gate runs in the persistent `gate/` slot, whose
/// tree outlives the run.
#[test]
fn a_gate_in_a_persistent_slot_cannot_poison_this_run_or_the_next() {
    let tmp = Scratch::new("slot");
    let repo = repo(&tmp.0);
    let script = poison_script(&tmp.0);
    fs::write(
        repo.join("swarm.toml"),
        format!(
            "[gate]\nfull_cmd = \"sh '{}'\"\n[slots]\ndisk_floor_gb = 0\n",
            script.display()
        ),
    )
    .unwrap();
    git(&repo, &["add", "swarm.toml"]);
    git(&repo, &["commit", "-qm", "config"]);
    let config_before = fs::read_to_string(repo.join(".git/config")).unwrap();
    for (round, branch) in ["integration/slot-1", "integration/slot-2"]
        .iter()
        .enumerate()
    {
        let name = format!("task-{round}.md");
        let one = task(&tmp.0, &name, &format!("echo {round} > file-{round}.txt\n"));
        let out = swarm(&tmp.0)
            .arg("run")
            .arg(&repo)
            .arg(branch)
            .arg(tmp.0.join(format!("run-{round}")))
            .args(["--no-auto-merge", "--no-broker", "--no-governor"])
            .arg(&one)
            .args(["--", "sh", "-se"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", describe(&out));
        assert_nothing_planted_ran(&tmp.0, &repo, &config_before, &out);
        let files = git(&repo, &["ls-tree", "-r", "--name-only", branch]);
        assert!(files.contains(&format!("file-{round}.txt")), "{files}");
    }
}
