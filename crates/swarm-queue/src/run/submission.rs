//! File ownership and interrupt recovery for scoped goal sessions. Only the
//! coordinator's packaged commit is eligible. Every replay takes the ordinary
//! integration, protection and test path, just like a new worker response.

use std::io;
use std::path::Path;
use std::sync::mpsc;

use super::worker::Worker;
use super::workspace::{
    contain, fetch_land_origin, fetch_ref_into_objects, fetch_submission, package, read_land_base,
    worker_tree_path,
};
use crate::autopilot::{check_paths, CheckedFile};
use crate::goal_guard::{Guard, Submission};
use crate::process::{checked, git, git_command, read_git, RunContext};
use crate::worker_git;

/// Prepare a worker's land request before assigning it to a lane or train.
/// Errors are contained and answered here; an empty submission is not an error.
pub(super) fn prepare_land_request(
    workspace: &Path,
    task_path: &Path,
    objects_repo: &Path,
    integration: &Path,
    tip: &str,
    ctx: &RunContext,
    reply: &mpsc::Sender<String>,
) -> Option<(String, String)> {
    let prepared = (|| -> io::Result<Option<(String, String)>> {
        let base = read_land_base(workspace)?;
        let Some(candidate) = package(workspace, &base, Some(task_path))? else {
            return Ok(None);
        };
        fetch_submission(objects_repo, workspace)?;
        let _ = fetch_land_origin(objects_repo, workspace);
        Ok(Some((base, candidate)))
    })();
    match prepared {
        Ok(Some(prepared)) => Some(prepared),
        Ok(None) => {
            let _ = reply.send("empty".to_owned());
            None
        }
        Err(err) => {
            contain(integration, tip, workspace, &err, ctx);
            let _ = reply.send("error".to_owned());
            None
        }
    }
}

fn checkpoint(index: usize) -> String {
    format!("refs/swarm/submitted/agent-{}", index + 1)
}

fn failed_checkpoint(index: usize) -> String {
    format!("refs/swarm/failed/agent-{}", index + 1)
}

/// Pin a rejected candidate commit in `<run-dir>/objects.git` so a resumed run
/// with `--restore-failed-edits` can restore its clean blobs when the base matches.
pub(super) fn save_failed_candidate(objects_repo: &Path, task: usize, commit: &str) {
    if !worker_git::is_object_id(commit) {
        return;
    }
    let _ = git(
        objects_repo,
        &["update-ref", &failed_checkpoint(task), commit],
    );
}

/// True when `previous_objects` holds a saved failed candidate for `task` whose
/// sole parent is `base`.
pub(super) fn has_matching_failed_candidate(
    previous_objects: &Path,
    task: usize,
    base: &str,
) -> bool {
    if !worker_git::real_dir(previous_objects) || !worker_git::is_object_id(base) {
        return false;
    }
    let name = failed_checkpoint(task);
    let Ok(id) = read_git(previous_objects, &["show-ref", "--verify", "--hash", &name]) else {
        return false;
    };
    if !worker_git::is_object_id(&id) {
        return false;
    }
    read_git(previous_objects, &["rev-list", "--parents", "-1", &id])
        .is_ok_and(|parents| parents == format!("{id} {base}"))
}

/// Restore clean regular-file blobs from a previous failed attempt into `tree`
/// when `previous_objects` contains a matching commit on the exact same `worker.base`.
pub(super) fn restore_failed_candidate(
    previous_objects: &Path,
    worker: &Worker<'_>,
    tree: &Path,
) -> io::Result<bool> {
    if !worker_git::real_dir(previous_objects) {
        return Ok(false);
    }
    let name = failed_checkpoint(worker.index);
    let Ok(id) = read_git(previous_objects, &["show-ref", "--verify", "--hash", &name]) else {
        return Ok(false);
    };
    worker_git::require_object_id(&id, "saved failed submission")?;
    let parents = read_git(previous_objects, &["rev-list", "--parents", "-1", &id])?;
    if parents != format!("{id} {}", worker.base) {
        return Ok(false);
    }
    fetch_ref_into_objects(worker.objects_repo, previous_objects, &id)?;
    let diff = read_git(
        tree,
        &[
            "diff",
            "--raw",
            "--no-ext-diff",
            "--ignore-submodules=none",
            "--no-renames",
            "-z",
            worker.base,
            &id,
            "--",
        ],
    )?;
    if diff.is_empty() {
        return Ok(false);
    }
    let mut files = Vec::new();
    let mut deletes = Vec::new();
    let mut fields = diff.split_terminator('\0');
    while let Some(meta) = fields.next() {
        let Some(path) = fields.next() else {
            return Ok(false);
        };
        if path.is_empty()
            || path.starts_with('/')
            || path
                .split('/')
                .any(|part| matches!(part, "" | "." | ".." | ".git" | ".swarm"))
        {
            return Ok(false);
        }
        let mut parts = meta.split_whitespace();
        let old = parts.next().unwrap_or_default().trim_start_matches(':');
        let new = parts.next().unwrap_or_default();
        match (old, new) {
            ("100644" | "100755" | "000000", "100644" | "100755") => {
                files.push(CheckedFile {
                    path: path.to_owned(),
                    executable: new == "100755",
                });
            }
            ("100644" | "100755", "000000") => {
                deletes.push(path.to_owned());
            }
            // Refuse symlinks, submodules, or unusual modes; start clean instead.
            _ => return Ok(false),
        }
    }
    if !files.is_empty() && !restore_edits(tree, &id, files)? {
        return Ok(false);
    }
    if !deletes.is_empty() {
        let root = worker_git::open_tree(tree)?;
        for path in deletes {
            root.remove(path)?;
        }
    }
    eprintln!(
        "swarm: restored failed agent-{} edits from {id}",
        worker.index + 1
    );
    Ok(true)
}

pub(crate) fn detect_submission_scope_drift(
    owned: &[String],
    touched: &[String],
) -> crate::repair_digest::ScopeDriftReport {
    crate::repair_digest::check_scope_drift(owned, touched)
}

/// Reject edits outside the goal before discarding any sibling work. Project
/// only regular file changes drawn from the trusted partition. The private
/// shadow index changes here, never the model's worktree or the user's index.
pub(super) fn prepare(
    guard: &Guard,
    worker: &Worker<'_>,
    tree: &Path,
    commit: String,
) -> io::Result<String> {
    let owned = guard.owned(worker.index)?;
    if owned.is_empty() {
        return Ok(commit); // Legacy sessions and the existing repair gate.
    }
    let base = worker.base;
    let files = check_paths(tree, base, &commit, &guard.paths)?;
    let touched: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
    let drift = detect_submission_scope_drift(owned, &touched);
    let peers: Vec<&str> = drift.out_of_scope.iter().map(String::as_str).collect();
    let result = if !drift.drifted {
        commit
    } else {
        let mut args = vec!["--literal-pathspecs", "reset", "-q", base, "--"];
        args.extend_from_slice(&peers);
        git(tree, &args)?;
        let staged = git(tree, &["write-tree"])?;
        if staged == read_git(tree, &["rev-parse", &format!("{base}^{{tree}}")])? {
            return Err(io::Error::other(format!(
                "agent-{} edited only another worker's files: {peers:?}",
                worker.index + 1
            )));
        }
        let id = git(
            tree,
            &[
                "commit-tree",
                &staged,
                "-p",
                base,
                "-m",
                &format!(
                    "swarm(agent-{}): integrate assigned files",
                    worker.index + 1
                ),
            ],
        )?;
        worker_git::require_object_id(&id, "scoped submission")?;
        check_paths(tree, base, &id, owned)?;
        git(tree, &["update-ref", "refs/swarm/submission", &id, &commit])?;
        eprintln!(
            "swarm: agent-{} excluded edits owned by another task: {peers:?}",
            worker.index + 1
        );
        id
    };
    if !guard.continuation {
        git(
            worker.objects_repo,
            &["update-ref", &checkpoint(worker.index), &result],
        )?;
    }
    Ok(result)
}

/// A missing checkpoint (including a signal before packaging) or a changed
/// base means fresh work. Never use a previous worker's checkout or index.
pub(super) fn recover(
    guard: &Guard,
    worker: &Worker<'_>,
    tree: &Path,
) -> io::Result<Option<String>> {
    let Some((previous, submission)) = guard.saved_submission(worker.index) else {
        return Ok(None);
    };
    guard.before_dispatch()?;
    if !worker_git::real_dir(previous) {
        return Err(io::Error::other(format!(
            "missing or redirected goal object store {}",
            previous.display()
        )));
    }
    let name = checkpoint(worker.index);
    let Ok(id) = read_git(previous, &["show-ref", "--verify", "--hash", &name]) else {
        return Ok(None);
    };
    worker_git::require_object_id(&id, "saved goal submission")?;
    let parents = read_git(previous, &["rev-list", "--parents", "-1", &id])?;
    let same_base = parents == format!("{id} {}", worker.base);
    if let Submission::Failed(expected) = submission {
        // The gate records its cherry-pick. Its committer timestamp can
        // differ from the packaged commit's even on the exact same base.
        worker_git::require_object_id(expected, "failed gate commit")?;
        let tested = read_git(previous, &["rev-list", "--parents", "-1", expected])?;
        if tested != format!("{expected} {}", worker.base) {
            return Ok(None);
        }
        let tree_id = |rev: &str| read_git(previous, &["rev-parse", &format!("{rev}^{{tree}}")]);
        if !same_base || tree_id(&id)? != tree_id(expected)? {
            return Err(io::Error::other(format!(
                "saved goal submission {name} differs from the failed candidate"
            )));
        }
    } else if !same_base {
        return Ok(None);
    }
    fetch_ref_into_objects(worker.objects_repo, previous, &id)?;
    let files = check_paths(tree, worker.base, &id, guard.owned(worker.index)?)?;
    if matches!(submission, Submission::Failed(_)) {
        // The runner must still run. Leave HEAD and the index at the verified
        // base so both the runner and the packager see the entire change.
        if restore_edits(tree, &id, files)? {
            eprintln!(
                "swarm: restored failed agent-{} patch {id} for correction",
                worker.index + 1
            );
        }
        return Ok(None);
    }
    git(tree, &["update-ref", "refs/swarm/submission", &id])?;
    eprintln!(
        "swarm: rechecking submitted agent-{} patch {id} without redispatch",
        worker.index + 1
    );
    Ok(Some(id))
}

/// Materialize only validated blobs in a fresh checkout. Limit the whole
/// snapshot before writing anything so oversized submissions start clean.
fn restore_edits(tree: &Path, id: &str, files: Vec<CheckedFile>) -> io::Result<bool> {
    let mut remaining = 8 * 1024 * 1024_usize;
    let mut edits = Vec::new();
    for file in files {
        let object = format!("{id}:{}", file.path);
        let size = read_git(tree, &["cat-file", "-s", &object])?
            .parse::<usize>()
            .map_err(io::Error::other)?;
        if size > remaining {
            return Ok(false);
        }
        let bytes = checked(
            git_command(tree)
                .env("GIT_NO_REPLACE_OBJECTS", "1")
                .env("GIT_NO_LAZY_FETCH", "1")
                .args(["cat-file", "blob", &object]),
            "read saved goal submission",
        )?
        .stdout;
        if bytes.len() != size {
            return Err(io::Error::other(format!("size mismatch for {object}")));
        }
        remaining -= size;
        edits.push((file, bytes));
    }
    let root = worker_git::open_tree(tree)?;
    for (file, bytes) in edits {
        root.write(file.path, &bytes, file.executable)?;
    }
    Ok(true)
}

pub(super) fn submission_changed_files(workspace: &Path, commit: &str) -> io::Result<Vec<String>> {
    let tree = worker_tree_path(workspace);
    let git_dir = if tree.join(".git").exists() {
        tree
    } else if let Some(run_dir) = workspace.parent() {
        let obj = run_dir.join("objects.git");
        if obj.is_dir() {
            obj
        } else {
            tree
        }
    } else {
        tree
    };
    let output = checked(
        git_command(&git_dir).args([
            "-c",
            "core.quotePath=false",
            "diff",
            "--name-only",
            "--no-renames",
            &format!("{commit}~1"),
            commit,
        ]),
        "list submission files",
    )?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::{detect_submission_scope_drift, prepare_land_request};
    use crate::process::{git, RunContext};
    use crate::run::workspace::publish_tip;
    use crate::worker_git;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;

    struct LandFixture {
        root: PathBuf,
        workspace: PathBuf,
        integration: PathBuf,
        objects: PathBuf,
        base: String,
    }

    impl LandFixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "swarm-land-preparation-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            let root = root.canonicalize().unwrap();
            let objects = root.join("objects.git");
            fs::create_dir(&objects).unwrap();
            git(&objects, &["init", "-q", "--bare"]).unwrap();
            let tree = git(&objects, &["write-tree"]).unwrap();
            let base = git(&objects, &["commit-tree", &tree, "-m", "base"]).unwrap();
            let workspace = root.join("agent-1");
            let integration = root.join("integration");
            worker_git::create_checkout(&workspace.join("tree"), &objects.join("objects"), &base)
                .unwrap();
            worker_git::create_checkout(&integration, &objects.join("objects"), &base).unwrap();
            worker_git::write_no_follow(&workspace.join("land-base"), &base).unwrap();
            publish_tip(&root.join("tip"), &base).unwrap();
            Self {
                root,
                workspace,
                integration,
                objects,
                base,
            }
        }

        fn edit(&self) {
            worker_git::open_tree(&self.workspace.join("tree"))
                .unwrap()
                .write("change.txt", b"change\n", false)
                .unwrap();
        }

        fn prepare(&self, objects: &Path) -> (Option<(String, String)>, mpsc::Receiver<String>) {
            let (sender, receiver) = mpsc::channel();
            let result = prepare_land_request(
                &self.workspace,
                &self.root.join("task.md"),
                objects,
                &self.integration,
                &self.base,
                &RunContext::isolated(true),
                &sender,
            );
            (result, receiver)
        }
    }

    impl Drop for LandFixture {
        fn drop(&mut self) {
            worker_git::forget(&self.workspace);
            worker_git::forget_tree(&self.integration);
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn land_preparation_replies_empty_without_containment() {
        let fixture = LandFixture::new();
        let (result, reply) = fixture.prepare(&fixture.objects);
        assert!(result.is_none());
        assert_eq!(reply.recv().unwrap(), "empty");
        assert!(!fixture.workspace.join("worker-error.log").exists());
    }

    #[test]
    fn land_preparation_contains_invalid_base() {
        let fixture = LandFixture::new();
        worker_git::write_no_follow(&fixture.workspace.join("land-base"), "invalid").unwrap();
        let (result, reply) = fixture.prepare(&fixture.objects);
        assert!(result.is_none());
        assert_eq!(reply.recv().unwrap(), "error");
        assert!(
            fs::read_to_string(fixture.workspace.join("worker-error.log"))
                .unwrap()
                .contains("merge base")
        );
        assert_eq!(
            git(&fixture.integration, &["rev-parse", "HEAD"]).unwrap(),
            fixture.base
        );
    }

    #[test]
    fn land_preparation_contains_failed_fetch() {
        let fixture = LandFixture::new();
        fixture.edit();
        let (result, reply) = fixture.prepare(&fixture.root.join("missing-objects"));
        assert!(result.is_none());
        assert_eq!(reply.recv().unwrap(), "error");
        assert!(fixture.workspace.join("worker-error.log").exists());
        assert_eq!(
            git(&fixture.integration, &["rev-parse", "HEAD"]).unwrap(),
            fixture.base
        );
    }

    #[test]
    fn land_preparation_returns_candidate_without_reply() {
        let fixture = LandFixture::new();
        fixture.edit();
        // A missing land-origin is deliberately best effort.
        let (result, reply) = fixture.prepare(&fixture.objects);
        let (base, candidate) = result.unwrap();
        assert_eq!(base, fixture.base);
        assert_eq!(
            git(&fixture.objects, &["rev-parse", &format!("{candidate}^")]).unwrap(),
            base
        );
        assert!(matches!(
            reply.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(!fixture.workspace.join("worker-error.log").exists());
    }

    #[test]
    fn scope_drift_exact_owned_file_matches() {
        let report = detect_submission_scope_drift(
            &["src/lib.rs".into(), "src/main.rs".into()],
            &["./src/lib.rs".into(), "src/main.rs".into()],
        );
        assert!(!report.drifted);
        assert_eq!(report.in_scope, vec!["./src/lib.rs", "src/main.rs"]);
        assert!(report.out_of_scope.is_empty());
    }

    #[test]
    fn scope_drift_directory_prefix_matches() {
        let report = detect_submission_scope_drift(
            &["src/".into()],
            &["src/run/submission.rs".into(), "./src/dag.rs".into()],
        );
        assert!(!report.drifted);
        assert_eq!(
            report.in_scope,
            vec!["src/run/submission.rs", "./src/dag.rs"]
        );
        assert!(report.out_of_scope.is_empty());
    }

    #[test]
    fn scope_drift_partitions_mixed_edits() {
        let report = detect_submission_scope_drift(
            &["src/a.rs".into()],
            &["src/a.rs".into(), "README.md".into()],
        );
        assert!(report.drifted);
        assert_eq!(report.in_scope, vec!["src/a.rs"]);
        assert_eq!(report.out_of_scope, vec!["README.md"]);
    }

    #[test]
    fn scope_drift_empty_touched_list() {
        let report = detect_submission_scope_drift(&["src/".into()], &[]);
        assert!(!report.drifted);
        assert!(report.in_scope.is_empty());
        assert!(report.out_of_scope.is_empty());
    }
}
