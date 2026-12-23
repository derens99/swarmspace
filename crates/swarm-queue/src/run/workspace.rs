//! Integration worktree, worker checkout seeding, submission packaging,
//! adoption, syncing, and Git cleanup helpers.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, RwLock};
use std::thread;
use std::time::Duration;

use swarm_workspace::{CheckpointStore, DiskBudget, SlotLease, SlotPool};

use crate::config::{repo_id_for, CommitStyle, SwarmConfig};
use crate::gate_pool::{in_memory_merge_tree, WarmCheckpointManager};
use crate::intent::{extract_task_summary, format_commit_message};
use crate::process::{checked, git, git_command, sync_commit_to_objects, RunContext};
use crate::worker_git;

use super::config::RunOptions;

pub(super) fn run_directory(path: &Path, repo: &Path) -> io::Result<PathBuf> {
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::other("run directory needs a name"))?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let directory = parent.canonicalize()?.join(name);
    if directory.starts_with(repo) {
        return Err(io::Error::other(
            "run directory must be outside the source checkout",
        ));
    }
    fs::create_dir(&directory)?;
    Ok(directory)
}

pub(super) fn repo_objects_dir(repo: &Path) -> io::Result<PathBuf> {
    let common = PathBuf::from(git(repo, &["rev-parse", "--git-common-dir"])?);
    let objects = if common.is_absolute() {
        common.join("objects")
    } else {
        repo.join(common).join("objects")
    };
    Ok(objects)
}

/// Integration checkout backed by an isolated bare object store
/// `<run-dir>/objects.git` (referencing the source repo's objects read-only via
/// Git alternates) so temporary/rejected worker objects never pollute the
/// source repository's `.git/objects`.
///
/// The gate runs worker-authored test code with this checkout as its working
/// directory, so the checkout is not a linked worktree of `objects.git` (a
/// test could follow `<tree>/.git` to that repository's configuration). Its
/// Git directory is kept by the coordinator outside the tree
/// (`<run-dir>/coordinator/integration/shadow.git`, or the slot's
/// `coord.git`), and every Git process for it is redirected there: see
/// [`worker_git::create_checkout`].
///
/// When persistent slots (`SlotPool`) are enabled, `path` points at the
/// persistent `<slots>/<repo-id>/gate/tree` checkout and `derived_dir` points
/// at `<slots>/<repo-id>/gate/derived` (outside `tree/` so `git clean` never
/// deletes incremental build artifacts).
pub(super) struct Integration {
    repo: PathBuf,
    pub objects_repo: PathBuf,
    pub path: PathBuf,
    pub slot_dir: Option<PathBuf>,
    pub derived_dir: Option<PathBuf>,
    slot_lease: Option<SlotLease>,
    removed: bool,
}

impl Integration {
    pub(super) fn create(
        repo: &Path,
        directory: &Path,
        base: &str,
        source_store: Option<&Path>,
    ) -> io::Result<Self> {
        let repo_objects = repo_objects_dir(repo)?;
        let objects_repo = init_objects_repo(directory, &repo_objects)?;
        fetch_resume_base(&objects_repo, source_store, base)?;
        let path = directory.join("integration");
        let base_id = git(
            &objects_repo,
            &["rev-parse", "--verify", &format!("{base}^{{commit}}")],
        )?;
        fs::create_dir(&path)?;
        worker_git::create_checkout(&path, &objects_repo.join("objects"), &base_id)?;
        Ok(Self {
            repo: repo.to_path_buf(),
            objects_repo,
            path,
            slot_dir: None,
            derived_dir: None,
            slot_lease: None,
            removed: false,
        })
    }

    pub(super) fn create_in_slot(
        repo: &Path,
        directory: &Path,
        base: &str,
        slot_pool: &SlotPool,
        source_store: Option<&Path>,
    ) -> io::Result<Self> {
        let repo_objects = repo_objects_dir(repo)?;
        let objects_repo = init_objects_repo(directory, &repo_objects)?;
        fetch_resume_base(&objects_repo, source_store, base)?;
        let mut lease = slot_pool.acquire_gate()?;
        lease.attach_run_objects(&objects_repo.join("objects"), &repo_objects)?;
        lease.sync_to_commit(base)?;
        // From here on test code runs in the slot's tree. Git for it goes
        // through the slot's own Git directory, which is outside the tree.
        // New commits live in that directory's object store until
        // `sync_commit_to_objects` copies them into the run's.
        worker_git::adopt_checkout(&lease.tree_dir, &lease.git_dir, None)?;
        // Ensure HEAD is detached (without touching working-tree files/mtimes) so
        // gate checks that assert detached HEAD succeed in persistent slots.
        git(&lease.tree_dir, &["update-ref", "--no-deref", "HEAD", base])?;
        let path = lease.tree_dir.clone();
        let slot_dir = Some(lease.slot_dir.clone());
        let derived_dir = Some(lease.derived_dir.clone());
        Ok(Self {
            repo: repo.to_path_buf(),
            objects_repo,
            path,
            slot_dir,
            derived_dir,
            slot_lease: Some(lease),
            removed: false,
        })
    }

    pub(super) fn objects_dir(&self) -> PathBuf {
        self.objects_repo.join("objects")
    }

    pub(super) fn mark_built(&mut self, commit: &str) {
        if let Some(ref mut lease) = self.slot_lease {
            let _ = lease.mark_built(commit);
        }
    }

    /// Ensure `commit` (created inside a standalone persistent `gate/tree`) is
    /// present in `self.objects_repo` so workers, watermarks, and publishers can
    /// read it directly from `objects.git`.
    pub(super) fn sync_commit_to_objects(&self, commit: &str) -> io::Result<()> {
        if self.slot_lease.is_none() || commit.is_empty() {
            return Ok(());
        }
        sync_commit_to_objects(&self.objects_repo, &self.path, commit)
    }

    /// Persist a fully verified/promoted commit to `gate/meta.tsv` (`head_sha`
    /// and `built_sha`) so `swarm slots status` reflects the latest landed tip.
    pub(super) fn record_promoted(&self, commit: &str) {
        if let Some(ref lease) = self.slot_lease {
            let _ = lease.record_promoted_on_disk(commit);
        }
    }

    /// Fetch only the final landed commit graph (`tip`) into `self.repo` and
    /// create `branch` atomically.
    pub(super) fn publish_branch(
        &self,
        branch: &str,
        base: &str,
        tip: &str,
        continuation: bool,
    ) -> io::Result<()> {
        self.sync_commit_to_objects(tip)?;
        if tip != base || !has_commit(&self.repo, tip)? {
            git(&self.objects_repo, &["update-ref", "refs/swarm/tip", tip])?;
            checked(
                git_command(&self.repo)
                    .args([
                        "fetch",
                        "--no-tags",
                        "--no-write-fetch-head",
                        "--no-auto-maintenance",
                        "--",
                    ])
                    .arg(&self.objects_repo)
                    .arg("refs/swarm/tip"),
                "fetch landed commits into source repository",
            )?;
        }
        let missing = "0".repeat(base.len());
        let expected = if continuation { base } else { &missing };
        git(
            &self.repo,
            &["update-ref", "--no-deref", branch, tip, expected],
        )?;
        Ok(())
    }

    fn remove_worktree(&self) -> io::Result<()> {
        if self.slot_lease.is_some() {
            // Persistent gate/ slot stays warm on disk; dropping SlotLease releases its flock.
            worker_git::forget_tree(&self.path);
            return Ok(());
        }
        worker_git::discard_checkout(&self.path);
        worker_git::remove_no_follow(&self.path)
    }

    pub(super) fn remove(mut self) -> io::Result<()> {
        self.remove_worktree()?;
        self.slot_lease = None;
        self.removed = true;
        Ok(())
    }
}

fn init_objects_repo(directory: &Path, repo_objects: &Path) -> io::Result<PathBuf> {
    let objects_repo = directory.join("objects.git");
    checked(
        git_command(directory)
            .args(["init", "--bare", "--quiet"])
            .arg(&objects_repo),
        "create isolated object store",
    )?;
    let alternates = objects_repo.join("objects/info/alternates");
    if let Some(parent) = alternates.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(&alternates, format!("{}\n", repo_objects.display()))?;
    Ok(objects_repo)
}

fn has_commit(repo: &Path, commit: &str) -> io::Result<bool> {
    Ok(git_command(repo)
        .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
        .output()?
        .status
        .success())
}

fn fetch_resume_base(
    objects_repo: &Path,
    source_store: Option<&Path>,
    base: &str,
) -> io::Result<()> {
    if let Some(source) = source_store {
        if !has_commit(objects_repo, base)? {
            fetch_ref_into_objects(objects_repo, source, base)?;
        }
        // Keep the base reachable even if baseline verification is interrupted.
        git(
            objects_repo,
            &["update-ref", "refs/swarm/resume-base", base],
        )?;
    }
    Ok(())
}

/// Construct a [`SlotPool`] for `repo` using `SwarmConfig` (if loaded) and CLI overrides.
pub(super) fn build_slot_pool(repo: &Path, options: &RunOptions<'_>) -> io::Result<SlotPool> {
    let repo_objects = repo_objects_dir(repo)?;
    let cfg = options.swarm_config.as_ref();
    let repo_id = cfg
        .map(|c| c.repo.id.trim())
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| repo_id_for(repo));
    let slots_base_root = cfg
        .map(|c| c.resolve_slots_base_root(&repo_id))
        .unwrap_or_else(SlotPool::default_slots_base_root);
    let cache_root = cfg
        .map(|c| c.resolve_cache_root(&repo_id))
        .unwrap_or_else(|| SlotPool::default_cache_root(&repo_id));
    let strategy = SlotPool::auto_strategy(&slots_base_root);
    let floor_gb = options.effective_disk_floor_gb();
    let max_total_gb = cfg.map_or(24.0, |c| c.slots.max_total_disk_gb);
    let build_slots = cfg.map_or(1, |c| c.slots.build_slots.max(1));
    let worker_slots = options
        .jobs
        .or_else(|| cfg.map(|c| c.slots.worker_slots))
        .unwrap_or(4)
        .max(1);
    SlotPool::new(
        slots_base_root,
        repo_id,
        cache_root,
        repo_objects,
        strategy,
        DiskBudget::from_gb(floor_gb, max_total_gb, build_slots),
        worker_slots,
    )
}

/// Expand `[cache.env]` placeholders (`{slot_dir}`, `{cache_dir}`) and ensure
/// `SWARM_DERIVED_DATA` points to `derived_dir` (outside `tree/`).
pub(super) fn expand_slot_cache_env(
    cfg: Option<&SwarmConfig>,
    slot_dir: &Path,
    derived_dir: &Path,
    cache_dir: &Path,
) -> BTreeMap<String, String> {
    let mut env = cfg
        .map(|c| c.expand_cache_env(slot_dir, &cache_dir.join("build-cache")))
        .unwrap_or_default();
    env.entry("SWARM_DERIVED_DATA".to_owned())
        .or_insert_with(|| derived_dir.to_string_lossy().into_owned());
    env
}

const SLOT_TREE_FILE: &str = "slot-tree-path";
const INITIAL_BASE_FILE: &str = "land-initial-base";

/// Resolve the active checkout tree for `workspace` (persistent slot tree while
/// leased, otherwise `<workspace>/tree`). The slot path is coordinator state:
/// it is kept outside the agent directory, where the worker cannot redirect it.
pub(super) fn worker_tree_path(workspace: &Path) -> PathBuf {
    recorded_slot_tree(workspace).unwrap_or_else(|| workspace.join("tree"))
}

pub(super) fn recorded_slot_tree(workspace: &Path) -> Option<PathBuf> {
    let recorded = worker_git::state_dir(workspace).join(SLOT_TREE_FILE);
    let raw = worker_git::read_no_follow(&recorded, 16 * 1024).ok()?;
    let tree = PathBuf::from(std::str::from_utf8(&raw).ok()?.trim_end_matches('\n'));
    (tree.is_absolute() && tree.is_dir() && !tree.is_symlink()).then_some(tree)
}

pub(super) fn save_worker_slot_tree(workspace: &Path, tree: &Path) -> io::Result<()> {
    fs::write(
        worker_git::ensure_state_dir(workspace)?.join(SLOT_TREE_FILE),
        format!("{}\n", tree.display()),
    )
}

pub(super) fn clear_worker_slot_tree(workspace: &Path) {
    let _ = fs::remove_file(worker_git::state_dir(workspace).join(SLOT_TREE_FILE));
    // Written by earlier versions inside the agent directory: never trust it.
    let _ = worker_git::remove_no_follow(&workspace.join(SLOT_TREE_FILE));
}

/// Record the commit a task's checkout started from. Coordinator state.
pub(super) fn save_initial_base(workspace: &Path, base: &str) -> io::Result<()> {
    fs::write(
        worker_git::ensure_state_dir(workspace)?.join(INITIAL_BASE_FILE),
        format!("{base}\n"),
    )
}

/// The commit recorded by [`save_initial_base`], or an empty string.
pub(super) fn initial_base(workspace: &Path) -> String {
    worker_git::read_reported_commit(&worker_git::state_dir(workspace).join(INITIAL_BASE_FILE))
        .unwrap_or_default()
}

fn published_tips() -> &'static Mutex<HashMap<PathBuf, HashSet<String>>> {
    static TIPS: OnceLock<Mutex<HashMap<PathBuf, HashSet<String>>>> = OnceLock::new();
    TIPS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn run_key(run_dir: &Path) -> PathBuf {
    run_dir
        .canonicalize()
        .unwrap_or_else(|_| run_dir.to_path_buf())
}

fn run_dir_of(workspace: &Path) -> &Path {
    workspace
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// True when this process published `commit` as a tip of the run that owns
/// `workspace`. The set lives in memory only, so no file can extend it.
pub(super) fn is_published_tip(workspace: &Path, commit: &str) -> bool {
    published_tips()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .get(&run_key(run_dir_of(workspace)))
        .is_some_and(|tips| tips.contains(commit))
}

/// The merge base a worker reported in `<agent-dir>/land-base`, which
/// `.swarm/land` rewrites. It is a request, not a fact: it
/// is accepted only when it is a commit id this run published as a tip.
pub(super) fn read_land_base(workspace: &Path) -> io::Result<String> {
    let path = workspace.join("land-base");
    let Some(text) = worker_git::read_control_file(&path) else {
        return Err(io::Error::other("the agent's land-base file is unreadable"));
    };
    let base = text.trim();
    require_published_tip(workspace, base)?;
    Ok(base.to_owned())
}

/// Whether the merge base the worker reported is exactly `tip`. The reported
/// value is only compared, never used: callers go on with `tip` itself.
pub(super) fn land_base_is(workspace: &Path, tip: &str) -> io::Result<bool> {
    let reported = worker_git::read_control_file(&workspace.join("land-base"))
        .ok_or_else(|| io::Error::other("the agent's land-base file is unreadable"))?;
    Ok(worker_git::is_object_id(tip) && reported.trim() == tip)
}

fn require_published_tip(workspace: &Path, commit: &str) -> io::Result<()> {
    worker_git::require_object_id(commit, "the agent's merge base")?;
    if is_published_tip(workspace, commit) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("the agent's merge base {commit} is not a tip this run published"),
        ))
    }
}

/// Fetch `ref_name` from the coordinator-owned repository `tree` into
/// `objects_repo`. Never pass a worker checkout: its commits are created in
/// `objects.git` directly, and `fetch_land_origin` imports the one commit a
/// worker makes itself.
pub(super) fn fetch_ref_into_objects(
    objects_repo: &Path,
    tree: &Path,
    ref_name: &str,
) -> io::Result<()> {
    checked(
        git_command(objects_repo)
            .args([
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--",
            ])
            .arg(tree)
            .arg(ref_name),
        "fetch worker ref into isolated object store",
    )?;
    Ok(())
}

impl Drop for Integration {
    fn drop(&mut self) {
        if !self.removed {
            if let Err(error) = self.remove_worktree() {
                eprintln!("swarm: {error}");
            }
        }
    }
}

/// Record why one task could not be handled and put the integration checkout
/// back on the tip, so one failure does not end the run.
pub(super) fn contain(
    tree: &Path,
    tip: &str,
    workspace: &Path,
    error: &io::Error,
    ctx: &RunContext,
) {
    eprintln!("swarm: {}: {error}", workspace.display());
    let _ = fs::create_dir_all(workspace);
    let _ = worker_git::write_no_follow(&workspace.join("worker-error.log"), format!("{error}\n"));
    let _ = git_command(tree).args(["cherry-pick", "--abort"]).output();
    let _ = reset(tree, tip, ctx);
}

pub(super) fn publish_tip(path: &Path, tip: &str) -> io::Result<()> {
    let run_dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    if worker_git::is_object_id(tip) {
        published_tips()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .entry(run_key(run_dir))
            .or_default()
            .insert(tip.to_owned());
    }
    let scratch = path.with_extension("new");
    fs::write(&scratch, format!("{tip}\n"))?;
    fs::rename(scratch, path)
}

pub(super) fn compose_commit_on_tip(
    objects_repo: &Path,
    base: &str,
    tip: &str,
    commit: &str,
) -> io::Result<Option<String>> {
    let Some(tree_oid) = in_memory_merge_tree(objects_repo, base, tip, commit)? else {
        return Ok(None);
    };
    let msg = git(objects_repo, &["log", "-1", "--format=%B", commit])
        .unwrap_or_else(|_| "swarm: composed landing".to_owned());
    let composed = git(
        objects_repo,
        &["commit-tree", &tree_oid, "-p", tip, "-m", &msg],
    )?;
    Ok(Some(composed))
}

/// The commit `.swarm/land` recorded before its first merge (the worker's own
/// work on its original base), imported into `repo`. The worker names it in
/// `<agent-dir>/land-origin`; it is used only if it is a full object id and
/// the object really is a commit. `None` otherwise.
pub(super) fn land_origin(repo: &Path, workspace: &Path) -> Option<String> {
    let origin = worker_git::read_reported_commit(&workspace.join("land-origin"))?;
    let tree = worker_tree_path(workspace);
    worker_git::import_worker_commit(repo, workspace, &tree, &origin).ok()?;
    Some(origin)
}

pub(super) fn fetch_land_origin(repo: &Path, workspace: &Path) -> io::Result<()> {
    match land_origin(repo, workspace) {
        Some(_) => Ok(()),
        None => Err(io::Error::other("land-origin commit not present")),
    }
}

/// Add `line` to `<tree>/<relative>` unless the file has it already. The file
/// is inside a checkout a worker may already have written in (its own
/// `.git/info/exclude`, say).
/// The file is read and rewritten through the checkout, never through a
/// symlink (see [`worker_git::TreeRoot`]).
pub(super) fn append_unique_tree_line(tree: &Path, relative: &str, line: &str) -> io::Result<()> {
    let checkout = worker_git::open_tree(tree)?;
    let mut text = checkout
        .read(relative, 1024 * 1024)
        .ok()
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .unwrap_or_default();
    if text.lines().any(|l| l == line) {
        return Ok(());
    }
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(line);
    text.push('\n');
    checkout.write(relative, text.as_bytes(), false)
}

pub(super) fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', r"'\''"))
}

/// Seed `tree` from the warm MVCC checkpoint manager when available (with automatic
/// Cargo path rebasing), initializing an isolated private `.git` directory so
/// parallel workers never share the integration worktree's index, and falling back
/// cleanly to `git clone` if warm seeding fails or is disabled.
pub(super) fn setup_worker_tree(
    repo: &Path,
    objects_dir: &Path,
    integration_path: &Path,
    warm_manager: Option<&RwLock<WarmCheckpointManager>>,
    checkout_commit: &str,
    tree: &Path,
    ctx: &RunContext,
) -> io::Result<()> {
    let repo_objects = repo_objects_dir(repo)?;
    if let Some(wm) = warm_manager {
        let seeded = {
            let guard = wm.read().unwrap_or_else(|p| p.into_inner());
            guard.latest_tip().map(str::to_owned).and_then(|cp_tip| {
                guard
                    .seed_checkout(&cp_tip, integration_path, tree)
                    .ok()
                    .map(|_| cp_tip)
            })
        };
        if let Some(cp_tip) = seeded {
            let init_res = (|| -> io::Result<()> {
                let git_entry = tree.join(".git");
                if let Ok(meta) = fs::symlink_metadata(&git_entry) {
                    if meta.is_dir() && !meta.file_type().is_symlink() {
                        fs::remove_dir_all(&git_entry)?;
                    } else {
                        fs::remove_file(&git_entry)?;
                    }
                }
                git(tree, &["init", "--quiet"])?;
                let alternates = ".git/objects/info/alternates";
                append_unique_tree_line(tree, alternates, &objects_dir.display().to_string())?;
                append_unique_tree_line(tree, alternates, &repo_objects.display().to_string())?;
                if cp_tip == checkout_commit {
                    git(tree, &["update-ref", "--no-deref", "HEAD", checkout_commit])?;
                    git(tree, &["read-tree", checkout_commit])?;
                    let _ = git_command(tree)
                        .args(["update-index", "--refresh"])
                        .output();
                } else {
                    git(
                        tree,
                        &[
                            "checkout",
                            "--quiet",
                            "--force",
                            "--detach",
                            checkout_commit,
                        ],
                    )?;
                    clean(tree, ctx)?;
                }
                Ok(())
            })();
            if init_res.is_ok() {
                return Ok(());
            }
            let _ = CheckpointStore::discard_checkout(tree);
        }
    }

    checked(
        git_command(repo)
            .args(["clone", "--quiet", "--no-checkout", "--"])
            .arg(repo)
            .arg(tree),
        "clone worker repository",
    )?;
    let alternates = ".git/objects/info/alternates";
    append_unique_tree_line(tree, alternates, &objects_dir.display().to_string())?;
    append_unique_tree_line(tree, alternates, &repo_objects.display().to_string())?;
    git(tree, &["checkout", "--quiet", "--detach", checkout_commit])?;
    Ok(())
}

const COMMIT_STYLE_FILE: &str = ".commit-style";

/// Persist resolved commit style (`author_name`, `author_email`, `subject_suffix`)
/// in `<run-dir>/.commit-style` so `package()` applies repo `[git]` settings
/// across every integration mode (`land`, `train`, `repair`).
pub(super) fn save_commit_style(directory: &Path, style: &CommitStyle) -> io::Result<()> {
    if style.author_name.is_none() && style.author_email.is_none() && style.subject_suffix.is_none()
    {
        return Ok(());
    }
    let mut out = String::new();
    if let Some(ref name) = style.author_name {
        out.push_str(&format!("author_name\t{name}\n"));
    }
    if let Some(ref email) = style.author_email {
        out.push_str(&format!("author_email\t{email}\n"));
    }
    if let Some(ref suffix) = style.subject_suffix {
        out.push_str(&format!("subject_suffix\t{suffix}\n"));
    }
    fs::write(directory.join(COMMIT_STYLE_FILE), out)
}

fn load_commit_style(workspace: &Path) -> CommitStyle {
    let Some(run_dir) = workspace.parent() else {
        return CommitStyle::default();
    };
    let Ok(raw) = fs::read_to_string(run_dir.join(COMMIT_STYLE_FILE)) else {
        return CommitStyle::default();
    };
    let mut style = CommitStyle::default();
    for line in raw.lines() {
        let Some((k, v)) = line.split_once('\t') else {
            continue;
        };
        let v = v.trim();
        if v.is_empty() {
            continue;
        }
        match k {
            "author_name" => style.author_name = Some(v.to_owned()),
            "author_email" => style.author_email = Some(v.to_owned()),
            "subject_suffix" => style.subject_suffix = Some(v.to_owned()),
            _ => {}
        }
    }
    style
}

/// `git add --all` in the coordinator's index for `tree`. Another process
/// reading the same index (a dashboard poll) may hold its lock for a moment.
fn stage_all(tree: &Path) -> io::Result<()> {
    let mut attempts = 0;
    loop {
        let output = git_command(tree)
            .args(["add", "--all"])
            .stdin(std::process::Stdio::null())
            .output()?;
        if output.status.success() {
            return Ok(());
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        attempts += 1;
        if attempts >= 100 || !stderr.contains("index.lock") {
            return Err(io::Error::other(format!(
                "git add --all failed ({}): {}",
                output.status,
                stderr.trim()
            )));
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Commit the worker clone's files on top of `parent` as the submission,
/// attaching deterministic `Swarm-Task`, `Swarm-Intent`, and `Swarm-Changes`
/// commit trailers (plus any repo `[git]` author/subject settings). Returns
/// `None` when the tree matches `parent`.
///
/// `parent` is treated as a value the worker may have chosen (callers read it
/// from `<agent-dir>/land-base`): it must be a commit id this run published as
/// a tip. Use [`package_on`] for a parent the coordinator picked itself.
pub(super) fn package(
    workspace: &Path,
    parent: &str,
    task_path: Option<&Path>,
) -> io::Result<Option<String>> {
    require_published_tip(workspace, parent)?;
    package_on(workspace, parent, task_path)
}

/// [`package`] for a `parent` chosen by the coordinator.
///
/// The files are snapshotted through the coordinator's own Git directory and
/// index for the checkout, so nothing in the worker's `.git` (config, hooks,
/// attributes, index) is read, and the objects are written straight into the
/// run's `objects.git`.
pub(super) fn package_on(
    workspace: &Path,
    parent: &str,
    task_path: Option<&Path>,
) -> io::Result<Option<String>> {
    worker_git::require_object_id(parent, "submission parent")?;
    // Checked again by every Git process below (see `contained_tree`).
    let tree = worker_git::contained_tree(&worker_tree_path(workspace))?;
    worker_git::ensure(workspace, &tree, parent)?;
    stage_all(&tree)?;
    let tree_id = git(&tree, &["write-tree"])?;
    let parent_tree = git(
        &tree,
        &[
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{parent}^{{tree}}"),
        ],
    )?;
    // Status and diffs of this checkout are now relative to `parent`.
    git(&tree, &["update-ref", "--no-deref", "HEAD", parent])?;
    if tree_id == parent_tree {
        return Ok(None);
    }
    let id = workspace.file_name().unwrap_or_default().to_string_lossy();
    let diff_output = checked(
        git_command(&tree).args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--cached",
            "--unified=0",
            "--no-renames",
            "--no-ext-diff",
            "--no-textconv",
            "--end-of-options",
            parent,
            "--",
        ]),
        "diff packaged submission",
    )?;
    let diff = String::from_utf8_lossy(&diff_output.stdout);
    let summary = task_path
        .and_then(|p| fs::read_to_string(p).ok())
        .map(|text| extract_task_summary(&text))
        .unwrap_or_default();
    let style = load_commit_style(workspace);
    let message = style.apply_to_message(&format_commit_message(&id, &summary, &diff));
    let mut cmd = git_command(&tree);
    if let Some(ref name) = style.author_name {
        cmd.env("GIT_AUTHOR_NAME", name)
            .env("GIT_COMMITTER_NAME", name);
    }
    if let Some(ref email) = style.author_email {
        cmd.env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_COMMITTER_EMAIL", email);
    }
    cmd.args(["commit-tree", &tree_id, "-p", parent, "-m", &message]);
    let out = checked(&mut cmd, "create packaged submission commit")?;
    let commit = String::from_utf8(out.stdout)
        .map_err(io::Error::other)?
        .trim()
        .to_owned();
    worker_git::require_object_id(&commit, "packaged submission")?;
    git(&tree, &["update-ref", "refs/swarm/submission", &commit])?;
    Ok(Some(commit))
}

/// Make the packaged submission of `workspace` readable from `tree`. It was
/// created in the run's `objects.git`, which the integration checkout shares
/// or reads through alternates, so this fetches from the coordinator's own
/// Git directory for the worker, never from the worker's repository.
pub(super) fn fetch_submission(tree: &Path, workspace: &Path) -> io::Result<()> {
    let shadow = worker_git::shadow_dir(workspace);
    if !shadow.join("HEAD").is_file() {
        return Ok(());
    }
    // Packaging normally writes directly into the run's object store.
    // Avoid starting fetch and upload-pack when the receiving checkout
    // already sees that commit. Git handles packed refs and separate stores.
    if let Some(commit) = worker_git::read_reported_commit(&shadow.join("refs/swarm/submission")) {
        if has_commit(tree, &commit)? {
            return Ok(());
        }
    }
    checked(
        git_command(tree)
            .args([
                "fetch",
                "--no-tags",
                "--no-write-fetch-head",
                "--no-auto-maintenance",
                "--no-recurse-submodules",
                "--",
            ])
            .arg(&shadow)
            .arg("refs/swarm/submission"),
        "fetch worker submission",
    )?;
    Ok(())
}

#[test]
fn fetch_submission_imports_missing_commits_and_reuses_local_objects() -> io::Result<()> {
    let root = std::env::temp_dir().join(format!("swarm-fetch-{}", std::process::id()));
    fs::create_dir(&root)?;
    let workspace = root.join("agent-1");
    let shadow = worker_git::shadow_dir(&workspace);
    fs::create_dir_all(&shadow)?;
    git(&shadow, &["init", "-q", "--bare"])?;
    let tree = git(&shadow, &["write-tree"])?;
    let id = git(&shadow, &["commit-tree", &tree, "-m", "submission"])?;
    git(&shadow, &["update-ref", "refs/swarm/submission", &id])?;
    let store = root.join("objects.git");
    fs::create_dir(&store)?;
    git(&store, &["init", "-q", "--bare"])?;
    assert!(!has_commit(&store, &id)?);
    fetch_submission(&store, &workspace)?;
    assert!(has_commit(&store, &id)?);
    // With transport disabled the second call must use the local commit.
    git(&store, &["config", "protocol.file.allow", "never"])?;
    fetch_submission(&store, &workspace)?;
    fs::remove_dir_all(root)
}

/// Check out a commit that the worker clone rebuilt on top of the tip.
pub(super) fn adopt(
    tree: &Path,
    workspace: &Path,
    commit: &str,
    ctx: &RunContext,
) -> io::Result<()> {
    fetch_submission(tree, workspace)?;
    reset(tree, commit, ctx)
}

/// Put the worker clone at the integration checkout's HEAD, which is `commit`,
/// preserving warm ignored build caches unless `--cold-gate` is active.
///
/// The files are moved through the coordinator's Git directory for the
/// checkout. The worker's own `.git` is then thrown away and recreated at
/// `commit`, so whoever works in the checkout next (the repair runner) starts
/// from a repository the previous agent could not configure.
pub(super) fn sync_worker(
    tree: &Path,
    workspace: &Path,
    commit: &str,
    ctx: &RunContext,
) -> io::Result<PathBuf> {
    worker_git::require_object_id(commit, "integration tip")?;
    let worker = worker_tree_path(workspace);
    let recreated = fs::symlink_metadata(&worker).is_err();
    if recreated {
        fs::create_dir_all(&worker)?;
    }
    let worker = worker_git::contained_tree(&worker)?;
    // A standalone gate slot keeps new commits in its own object store.
    let objects_repo = run_dir_of(workspace).join("objects.git");
    if objects_repo.is_dir() {
        sync_commit_to_objects(&objects_repo, tree, commit)?;
    }
    worker_git::ensure(workspace, &worker, commit)?;
    if recreated {
        // The coordinator made this directory itself: it is the checkout now.
        worker_git::record_tree_identity(&worker_git::shadow_dir(workspace), &worker)?;
    }
    git(
        &worker,
        &["checkout", "--quiet", "--force", "--detach", commit],
    )?;
    clean(&worker, ctx)?;
    let mut alternates = Vec::new();
    if let Ok(objects) = repo_objects_dir(tree) {
        alternates.push(objects);
    }
    worker_git::rekey_worker_git(&worker, commit, &alternates)?;
    Ok(worker)
}

pub(super) fn reset(tree: &Path, commit: &str, ctx: &RunContext) -> io::Result<()> {
    git(tree, &["reset", "--hard", commit])?;
    clean(tree, ctx)
}

/// Remove untracked files from a checkout. Ignored files, which are mostly
/// build output, stay unless the run asked for cold test runs, so incremental
/// builds stay warm.
pub(super) fn clean(tree: &Path, ctx: &RunContext) -> io::Result<()> {
    let flags = match ctx.keep_ignored() {
        true => "-ffd",
        false => "-ffdx",
    };
    git(tree, &["clean", flags])?;
    Ok(())
}
