//! Bounded, explicit local execution of the reviewer's highest ranked observation.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::config::{expand_swarm_path, repo_id_for};
use crate::inspection::inspect;
use crate::json::{field, obj, string, strings};
use crate::json::{parse_json, JsonVal as J};
use crate::plan::{analyze_plan, format_plan_json};
use crate::process::{gate_shell, read_git, spawn_in_group, wait_limited, RunContext};
use crate::repository::checkout;
use crate::review::{Choice, Review, GOAL};
use crate::run_record::{load_run_manifest, save_manifest_extra};
use crate::sha256::sha256_hex;
use crate::util::{now_unix, sh_quote};

mod discovery;
mod guard;
mod policy;
mod state;
mod workers;

use crate::review::state::{ancestor, is_commit};
use guard::main_tip;
pub(crate) use guard::{check_paths, CheckedFile, Guard};
use policy::{Policy, Rule};
use state::{quarantined_count, record_quarantine, save, update};
pub(crate) use workers::{runner_label, select_worker, settings};

/// Action taken when an autopilot iteration fails a worker, gate, or goal check.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnFailureMode {
    /// Default: stop for human review (`--acknowledge <attempt>` to clear).
    #[default]
    Pause,
    /// Quarantine the failing candidate revision in `quarantine.json` and move on.
    Skip,
}

impl std::str::FromStr for OnFailureMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "pause" => Ok(Self::Pause),
            "skip" => Ok(Self::Skip),
            other => Err(format!(
                "--on-failure needs 'pause' or 'skip', got '{other}'"
            )),
        }
    }
}

pub struct Options {
    pub policy: Option<PathBuf>,
    pub runs: Vec<PathBuf>,
    pub execute: bool,
    pub auto_merge: bool,
    pub iterations: usize,
    pub until_empty: bool,
    pub timeout: Duration,
    pub max_cost_usd: Option<f64>,
    pub on_failure: OnFailureMode,
    pub repair: bool,
    pub acknowledge: Option<String>,
}

pub fn preview(path: &Path, policy: Option<&Path>, runs: &[PathBuf]) -> io::Result<Review> {
    let (repo, _) = checkout(path)?;
    let default = runtime_root(&repo)?.join("policy.json");
    Policy::load(&repo, policy.unwrap_or(&default), runs)?.review(&repo)
}

fn runtime_root(repo: &Path) -> io::Result<PathBuf> {
    let root =
        std::path::absolute(expand_swarm_path("~/.swarm/autopilot").join(repo_id_for(repo)))?;
    for dir in root.ancestors() {
        if dir.try_exists()? {
            if dir.canonicalize()?.starts_with(repo) {
                return Err(io::Error::other("keep SWARM_HOME outside the checkout"));
            }
            break;
        }
    }
    Ok(root)
}

mod execute;
pub use execute::run;

pub(crate) fn account_run(
    total: &mut Option<f64>,
    cap: Option<f64>,
    run: &Path,
    repo: &Path,
) -> io::Result<()> {
    *total = total
        .zip(read_run_cost_usd(run, repo))
        .map(|(spent, cost)| spent + cost)
        .filter(|spent| spent.is_finite());
    if cap.is_some() && total.is_none() {
        return Err(io::Error::other(format!(
            "unknown runner cost for {} with --max-cost-usd, review before continuing",
            run.display()
        )));
    }
    Ok(())
}

fn read_run_cost_usd(run: &Path, repo: &Path) -> Option<f64> {
    // An earlier unpriced invocation can be hidden by a later priced log.
    if run.is_symlink() || run.join("cost-cap-unenforced").try_exists().ok()? {
        return None;
    }
    if let Some(record) = state::read(&run.join("cost.json")).ok()? {
        return record
            .get("total_usd")
            .or_else(|| record.get("total_cost_usd"))
            .and_then(J::as_f64)
            .filter(|n| *n >= 0.0);
    }
    let cfg = crate::config::SwarmConfig::load_for_repo(repo).ok()?;
    let pricing = crate::cost::PricingTable::from_config(cfg.as_ref());
    let disposition = crate::run_record::load_run_disposition(run).ok()?;
    crate::cost::RunCosts::read_with_pricing(run, &disposition, &pricing)
        .ok()?
        .total
        .filter(|n| n.is_finite() && *n >= 0.0)
}

fn baseline(
    repo: &Path,
    base: &str,
    folder: &Path,
    rule: &Rule,
    ctx: &RunContext,
) -> io::Result<bool> {
    let tree = folder.join("baseline");
    // A checkout with no path back to the repository's Git directory: the
    // goal check is a command from the policy file, run with this tree as
    // its working directory.
    fs::create_dir(&tree)?;
    let result = (|| {
        crate::worker_git::create_detached_checkout(repo, &tree, base)?;
        if ctx.stopped() {
            return Err(io::Error::other("stopped before goal baseline"));
        }
        let log = fs::File::create(folder.join("baseline.log"))?;
        let mut cmd = gate_shell(ctx, &rule.check, &tree);
        cmd.stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log);
        let mut child = spawn_in_group(&mut cmd)?;
        match wait_limited(&mut child, None, ctx)?.and_then(|s| s.code()) {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(io::Error::other(
                "goal baseline unavailable or timed out. Inspect baseline.log",
            )),
        }
    })();
    crate::worker_git::remove_checkout(&tree)?;
    result
}

fn verify(
    repo: &Path,
    run: &Path,
    choice: &Choice,
    branch: &str,
    guard: &Guard,
) -> io::Result<String> {
    let report = inspect(repo, &[run.to_owned()])?;
    let info = &report.runs[0];
    let manifest = load_run_manifest(run)?;
    let tip = &info.verified_tip;
    if manifest.base != guard.base
        || manifest.branch != branch
        || info.completed != ["agent-1"]
        || !info.pending.is_empty()
        || info.destination.needs_review
        || !info.concerns.is_empty()
        || info
            .publication
            .as_ref()
            .is_none_or(|p| p.status != "published" || &p.tip != tip)
        || read_git(
            repo,
            &["rev-parse", "--verify", &format!("refs/heads/{branch}")],
        )? != *tip
        || choice.id != guard.id
        || !ancestor(repo, &guard.base, tip)
    {
        return Err(io::Error::other("cannot confirm the published candidate"));
    }
    guard.check_diff(repo, &guard.base, tip)?;
    Ok(tip.clone())
}

#[cfg(test)]
mod tests {
    use super::policy::check_inputs;
    use super::*;
    use std::os::unix::fs::symlink;

    pub(super) fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(crate::util::unique_run_id(
            &format!("pilot-{name}-{nanos}-"),
            now_unix(),
        ));
        fs::create_dir(&path).unwrap();
        path.canonicalize().unwrap()
    }

    fn guard_repo() -> PathBuf {
        use crate::process::git;
        let repo = scratch("guard");
        git(&repo, &["init", "-b", "main"]).unwrap();
        git(&repo, &["commit", "--allow-empty", "-m", "base"]).unwrap();
        repo
    }

    #[test]
    fn p2_guards_exact_paths_and_modes() {
        use crate::process::git;
        let repo = guard_repo();
        let allowed = [String::from("a file")];
        assert!(check_paths(&repo, "HEAD", "HEAD", &allowed).is_err());
        fs::write(repo.join("a file"), "text").unwrap();
        git(&repo, &["add", "--chmod=-x", "a file"]).unwrap();
        let tree = git(&repo, &["write-tree"]).unwrap();
        let files = check_paths(&repo, "HEAD", &tree, &allowed).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, allowed[0]);
        assert!(!files[0].executable);
        assert!(check_paths(&repo, "HEAD", &tree, &["a".into()]).is_err());
        assert!(check_paths(&repo, &tree, "HEAD", &allowed).is_err());
        git(&repo, &["update-index", "--chmod=+x", "a file"]).unwrap();
        let executable = git(&repo, &["write-tree"]).unwrap();
        assert!(check_paths(&repo, &tree, &executable, &allowed).is_err());
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn p2_guards_review_matches_saved_revisions_and_main_history() {
        use crate::review::state::{completed, is_quarantined};
        let repo = guard_repo();
        let dir = state::directory(&repo).unwrap();
        fs::create_dir(&dir).unwrap();
        let revision = "a".repeat(64);
        let other = "b".repeat(64);
        assert!(!completed(&repo, &revision).unwrap());
        let tip = read_git(&repo, &["rev-parse", "HEAD"]).unwrap();
        let record = obj([
            ("revision", string(&revision)),
            ("state", string("merged")),
            ("merged_tip", string(&tip)),
        ]);
        save(&dir.join("active.json"), &record).unwrap();
        state::finish(&dir, &record).unwrap();
        assert!(completed(&repo, &revision).unwrap());
        assert!(!completed(&repo, &other).unwrap());
        record_quarantine(&dir, "choice", "task", &other, "failure").unwrap();
        assert!(is_quarantined(&repo, &other).unwrap());
        assert!(!is_quarantined(&repo, &revision).unwrap());
        crate::process::git(&repo, &["branch", "-m", "former-main"]).unwrap();
        assert!(completed(&repo, &revision).is_err());
        fs::remove_dir_all(repo).unwrap();
    }

    #[test]
    fn p1_autopilot_unknown_cost_is_distinct_from_zero_and_overrides_later_total() {
        let root = scratch("cost");
        let run = root.join("run");
        fs::create_dir_all(run.join("agent-1")).unwrap();
        fs::write(run.join("agent-1/agent.log"), "no usage\n").unwrap();
        assert_eq!(read_run_cost_usd(&run, &root), None);
        let path = run.join("cost.json");
        for bad in ["{", "{}", r#"{"total_usd":null}"#, r#"{"total_usd":-1}"#] {
            fs::write(&path, bad).unwrap();
            assert_eq!(read_run_cost_usd(&run, &root), None);
        }
        fs::write(&path, r#"{"total_usd":0}"#).unwrap();
        assert_eq!(read_run_cost_usd(&run, &root), Some(0.0));
        fs::write(&path, r#"{"total_usd":1.25}"#).unwrap();
        assert_eq!(read_run_cost_usd(&run, &root), Some(1.25));
        fs::write(run.join("cost-cap-unenforced"), "agent-1").unwrap();
        assert_eq!(read_run_cost_usd(&run, &root), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn p1_autopilot_restart_requires_review_after_unknown_spend() {
        let dir = scratch("restart");
        let mut total = Some(0.25);
        let run = dir.join("run");
        let reason = account_run(&mut total, Some(1.0), &run, &dir).unwrap_err();
        assert!(total.is_none());
        assert!(account_run(&mut total, None, &run, &dir).is_ok());
        let record = obj([
            ("repository", string(dir.display())),
            ("attempt", string("123-4")),
            ("run", string(dir.join("run").display())),
            ("state", string("review")),
            ("reason", string(reason)),
        ]);
        save(&dir.join("active.json"), &record).unwrap();
        let err = state::reconcile(&dir, &dir, None, true).unwrap_err();
        assert!(err.to_string().contains("--max-cost-usd"));
        assert!(dir.join("active.json").is_file());
        assert!(state::reconcile(&dir, &dir, Some("123-4"), true).unwrap());
        assert!(dir.join("reviewed-123-4.json").is_file());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn p1_autopilot_exact_paths_and_trusted_inputs() {
        let root = scratch("paths");
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        symlink(&root, repo.join("link")).unwrap();
        let runner = repo.join("runner");
        symlink("/bin/sh", &runner).unwrap();
        let profile = obj([("runner", J::Arr(vec![string(runner.display())]))]);
        assert!(workers::profiles(&profile, &repo).is_err());
        for path in [
            "link/file",
            ".Git/config",
            ".SWARM/local.toml",
            ".GitHub/x",
            "Swarm.toml",
            ":(glob)x",
            "src/*.rs",
            "src/../x",
            "a//b",
            " x",
        ] {
            assert!(policy::validate_path(&repo, path, false).is_err(), "{path}");
        }
        policy::validate_path(&repo, "src/new file.rs", false).unwrap();
        let path = root.join("policy.json");
        fs::write(&path, "{}").unwrap();
        let inputs = [(path.clone(), sha256_hex(b"{}"))];
        check_inputs(&repo, &inputs).unwrap();
        assert!(policy::read_input(&repo, &repo.join("link/policy.json")).is_err());
        fs::hard_link(&path, repo.join("alias")).unwrap();
        assert!(check_inputs(&repo, &inputs).is_err());
        fs::remove_file(&path).unwrap();
        symlink(repo.join("alias"), &path).unwrap();
        assert!(check_inputs(&repo, &inputs).is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn p1_autopilot_rejects_ambiguous_policy_and_comment_commands() {
        for key in ["test", "check"] {
            for bad in [" ", " # no check", "-c", " -e", "true\nfalse"] {
                assert!(policy::command(&obj([(key, string(bad))]), key).is_err());
            }
            let valid = obj([(key, string("test -f 'a b' && true"))]);
            assert_eq!(
                policy::command(&valid, key).unwrap(),
                "test -f 'a b' && true"
            );
        }
        let root = scratch("policy");
        let repo = root.join("repo");
        fs::create_dir(&repo).unwrap();
        let path = root.join("policy.json");
        let raw = format!(
            r#"{{"repository":"{}","goal":"run-clarity","runner":["/bin/sh"],"tasks":[],"test":"true"}}"#,
            repo.display()
        );
        fs::write(&path, &raw).unwrap();
        Policy::load(&repo, &path, &[]).unwrap();
        for fields in [
            r#""test":"false","#,
            r#""recent_runs":1.00000000000000001,"#,
        ] {
            fs::write(&path, raw.replacen('{', &format!("{{{fields}"), 1)).unwrap();
            assert!(Policy::load(&repo, &path, &[]).is_err());
        }
        fs::remove_dir_all(root).unwrap();
    }
}
