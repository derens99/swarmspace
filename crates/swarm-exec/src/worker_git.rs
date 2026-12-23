//! Coordinator-owned Git state for worker-writable checkouts.
//!
//! A worker may write anything inside its checkout, including `.git/config`,
//! `.git/info/attributes`, hooks and nested repositories. Git treats all of
//! those as instructions (`core.fsmonitor`, filter and diff drivers,
//! `core.sshCommand`, ...), so the coordinator must never run Git with a
//! worker's `.git` as its repository.
//!
//! Instead every worker checkout gets a *shadow* Git directory under
//! `<run-dir>/coordinator/<agent>/shadow.git`, a location workers are not told
//! about and do not need write access to. It holds the coordinator's own
//! `HEAD`, index, refs, config and `info/exclude` for the worker's files, and
//! writes objects straight into the run's `objects.git`.
//! [`crate::process::git_command`] redirects every Git process aimed at a
//! shadowed checkout to `--git-dir=<shadow> --work-tree=<checkout>`, so call
//! sites keep passing the checkout path and never read worker configuration.
//!
//! The same directory holds the other state only the coordinator may write:
//! the worker PID record, kill and rescue markers, the persistent-slot tree
//! path and the task's initial base.
//!
//! Checkouts the coordinator runs test code in (the integration checkout,
//! gate lanes, final-check and baseline checkouts, the persistent `gate/`
//! slot) get the same treatment, because a test can write whatever a worker
//! can: see [`create_checkout`]. Their `.git` is a small stand-in that lets
//! the tests ask Git read-only questions (`git rev-parse HEAD`, `git
//! status`); it is rewritten before every gate command and never read by the
//! coordinator.
//!
//! Every Git process for a redirected checkout is started with the checkout
//! directory already open (see [`open_checkout`]): the child `fchdir`s to the
//! verified descriptor and uses `--work-tree=.`, so swapping the path for a
//! symlink or for another directory after the check cannot redirect it.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock};

use crate::process::{checked, git, git_command};

// The symlink-safe file helpers live in `swarm-workspace`, which the slot pool
// (a crate this one depends on) hardens its own leases with.
use swarm_workspace::nofollow::{self, DirHandle, DIR_HANDLES};
pub use swarm_workspace::nofollow::{
    append_no_follow, copy_no_follow, create_no_follow, open_regular_no_follow,
    read_file_no_follow, read_no_follow, read_text_no_follow, real_dir, remove_no_follow,
    require_real_dir, write_no_follow, write_private_file,
};
pub use swarm_workspace::nofollow::{is_object_id, read_control_file};

/// Directory under the run directory that only the coordinator writes.
pub const STATE_DIR: &str = "coordinator";
const SHADOW: &str = "shadow.git";
const IMPORT: &str = "import.git";
/// Inside a coordinator Git directory: device and inode of the checkout
/// directory as the coordinator created it.
const TREE_ID: &str = "swarm-tree-id";
/// Checkouts, other than `<agent>/tree`, that every process recognizes from
/// the run directory's layout.
const NAMED_CHECKOUTS: [&str; 1] = ["integration"];

/// `Err` unless `value` is a full object name. `what` names the value.
pub fn require_object_id(value: &str, what: &str) -> io::Result<()> {
    if is_object_id(value) {
        return Ok(());
    }
    let shown: String = value.chars().take(80).collect();
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("{what} is not a commit id: {shown:?}"),
    ))
}

/// The coordinator-only directory for the agent whose files live in
/// `workspace` (`<run-dir>/<agent>` maps to `<run-dir>/coordinator/<agent>`).
pub fn state_dir(workspace: &Path) -> PathBuf {
    let run_dir = workspace
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    run_dir
        .join(STATE_DIR)
        .join(workspace.file_name().unwrap_or_default())
}

/// Like [`state_dir`], created on demand.
pub fn ensure_state_dir(workspace: &Path) -> io::Result<PathBuf> {
    let dir = state_dir(workspace);
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The shadow Git directory of `workspace`, whether or not it exists yet.
pub fn shadow_dir(workspace: &Path) -> PathBuf {
    state_dir(workspace).join(SHADOW)
}

/// Where Git runs instead of a worker's own `.git`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Redirect {
    pub git_dir: PathBuf,
    pub work_tree: PathBuf,
    /// The run's shared object directory (`<run-dir>/objects.git/objects`).
    pub objects: PathBuf,
    /// A checkout the coordinator runs test code in: its `.git` stand-in is
    /// rewritten before every gate command (see [`prepare_gate_checkout`]).
    pub gate_checkout: bool,
}

fn registry() -> &'static Mutex<HashMap<PathBuf, Redirect>> {
    static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Redirect>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

// Resolve aliases in the parent only. A replaced checkout must still hit
// its original registration so open_checkout can reject the new directory.
fn registry_key(tree: &Path) -> Option<PathBuf> {
    let parent = tree.parent()?;
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    Some(parent.canonicalize().ok()?.join(tree.file_name()?))
}

fn register(redirect: Redirect) {
    let key = registry_key(&redirect.work_tree);
    let mut entries = registry().lock().unwrap_or_else(|p| p.into_inner());
    if let Some(key) = key {
        entries.insert(key, redirect.clone());
    }
    entries.insert(redirect.work_tree.clone(), redirect);
}

fn shadow_ready(git_dir: &Path) -> bool {
    git_dir.join("HEAD").is_file()
}

/// A service caller supplies a path, never authority to select a checkout.
/// Only use the registered spelling, including for a leased warm slot. The
/// layout fallback in redirect_for is intentionally unavailable here.
pub fn service_worker_tree(run: &Path, requested: &Path) -> io::Result<PathBuf> {
    let denied = || {
        io::Error::other(format!(
            "{} is not a worker of {}",
            requested.display(),
            run.display()
        ))
    };
    let registered = registry().lock().unwrap_or_else(|e| e.into_inner());
    for redirect in registered.values().filter(|r| !r.gate_checkout) {
        let Some(agent) = redirect.git_dir.parent().and_then(Path::file_name) else {
            continue;
        };
        if !agent.as_encoded_bytes().starts_with(b"agent-")
            || redirect.git_dir != shadow_dir(&run.join(agent))
            || (requested != redirect.work_tree
                && redirect.work_tree.canonicalize().as_deref().ok() != Some(requested))
        {
            continue;
        }
        if recorded_tree_identity(&redirect.git_dir).is_none() {
            return Err(denied());
        }
        open_checkout(redirect)?;
        return Ok(redirect.work_tree.clone());
    }
    Err(denied())
}

/// The shadow that replaces `<dir>/.git`, if `dir` is a worker checkout.
///
/// `<run-dir>/<agent>/tree` is recognized from the layout alone, so other
/// processes (`swarm viz`, the MCP server) get the same answer. Persistent
/// slot trees live elsewhere and are registered by the worker's own process.
pub fn redirect_for(dir: &Path) -> Option<Redirect> {
    let lookup = |path: &Path| {
        registry()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(path)
            .cloned()
    };
    let registered = lookup(dir).or_else(|| lookup(&registry_key(dir)?));
    if let Some(redirect) = registered {
        if shadow_ready(&redirect.git_dir) {
            return Some(redirect);
        }
    }
    // A layout shadow also takes precedence over a link to another
    // registered checkout, even when this process did not register it.
    layout_redirect(dir)
        .or_else(|| lookup(&dir.canonicalize().ok()?).filter(|r| shadow_ready(&r.git_dir)))
}

fn layout_redirect(dir: &Path) -> Option<Redirect> {
    let name = dir.file_name()?;
    let gate_checkout = name != "tree";
    let workspace = if !gate_checkout {
        dir.parent()?
    } else if NAMED_CHECKOUTS.iter().any(|known| name == *known) {
        dir
    } else {
        return None;
    };
    let git_dir = shadow_dir(workspace);
    if !shadow_ready(&git_dir) {
        return None;
    }
    Some(Redirect {
        git_dir,
        work_tree: dir.to_path_buf(),
        objects: run_objects(workspace),
        gate_checkout,
    })
}

/// The directory whose name keys the coordinator state of the checkout
/// `tree`: the agent or lane directory for `<dir>/tree`, else `tree` itself.
fn checkout_workspace(tree: &Path) -> &Path {
    match (tree.file_name(), tree.parent()) {
        (Some(name), Some(parent)) if name == "tree" && !parent.as_os_str().is_empty() => parent,
        _ => tree,
    }
}

/// Device and inode of the directory at `tree`, itself (not a link's target).
#[cfg(unix)]
fn directory_identity(tree: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let meta = fs::symlink_metadata(tree).ok()?;
    meta.is_dir().then(|| (meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn directory_identity(_tree: &Path) -> Option<(u64, u64)> {
    None
}

/// Remember which directory `tree` is, in the coordinator Git directory that
/// serves it. Called when the coordinator itself created or rebuilt the
/// checkout; every later Git process is refused unless it finds that same
/// directory at the path.
pub fn record_tree_identity(git_dir: &Path, tree: &Path) -> io::Result<()> {
    match directory_identity(tree) {
        Some((dev, ino)) => fs::write(git_dir.join(TREE_ID), format!("{dev} {ino}\n")),
        None => remove_no_follow(&git_dir.join(TREE_ID)),
    }
}

fn recorded_tree_identity(git_dir: &Path) -> Option<(u64, u64)> {
    let text = read_control_file(&git_dir.join(TREE_ID))?;
    let mut fields = text.split_whitespace();
    let dev = fields.next()?.parse().ok()?;
    let ino = fields.next()?.parse().ok()?;
    Some((dev, ino))
}

/// A checkout that was verified for one Git process.
pub enum OpenCheckout {
    /// The directory, held open: the child changes into it by descriptor.
    Handle(DirHandle),
    /// Platforms without directory handles: the resolved path, checked
    /// immediately before use (see [`contained_tree`]).
    Path(PathBuf),
}

/// Verify the checkout a redirected Git process is about to use.
///
/// Where directory handles exist the directory is opened without following a
/// symlink and compared with the device and inode recorded when the
/// coordinator created it. The caller hands the descriptor to the child, so
/// nothing that happens to the path afterwards matters. A checkout that was
/// replaced by a symlink, by a file or by another directory is refused.
pub fn open_checkout(redirect: &Redirect) -> io::Result<OpenCheckout> {
    if !DIR_HANDLES {
        return contained_tree(&redirect.work_tree).map(OpenCheckout::Path);
    }
    let handle = DirHandle::open(&redirect.work_tree)?;
    match recorded_tree_identity(&redirect.git_dir) {
        Some(expected) if expected != handle.identity => Err(io::Error::other(format!(
            "{} is not the directory the coordinator created",
            redirect.work_tree.display()
        ))),
        _ => Ok(OpenCheckout::Handle(handle)),
    }
}

fn run_objects(workspace: &Path) -> PathBuf {
    workspace
        .parent()
        .unwrap_or(Path::new("."))
        .join("objects.git")
        .join("objects")
}

/// `tree` resolved, provided it is a real directory that sits exactly where
/// its path says: its parent may be reached through links the user set up,
/// but the last component must not be a symlink, so the result is never a
/// place the worker chose.
///
/// This is a check of the path, so by itself it leaves a window between the
/// check and the use. Coordinator Git processes do not rely on it: they are
/// handed the verified directory as an open descriptor (see
/// [`open_checkout`]). It remains the only check on platforms without
/// directory handles, and for the few places that read or write a file of
/// the checkout by path.
pub fn contained_tree(tree: &Path) -> io::Result<PathBuf> {
    let refuse = || {
        io::Error::other(format!(
            "{} is not a directory inside its run",
            tree.display()
        ))
    };
    if !real_dir(tree) {
        return Err(refuse());
    }
    let name = tree.file_name().ok_or_else(refuse)?;
    let parent = tree
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let resolved = tree.canonicalize()?;
    if resolved == parent.join(name) {
        Ok(resolved)
    } else {
        Err(refuse())
    }
}

/// A checkout opened for file operations beneath it.
///
/// A worker owns everything inside its checkout, and test code everything
/// inside a gate checkout: any directory there, `.swarm/` included, may be
/// replaced by a symlink at any moment. Where directory handles exist the
/// checkout is therefore opened once, verified, and every file below it is
/// reached component by component through descriptors, never following a
/// symlink. A path that was swapped, before or after the check, cannot send
/// a read, a write or a removal anywhere else.
pub enum TreeRoot {
    Handle(DirHandle),
    /// Platforms without directory handles: the resolved path. Every
    /// directory on the way to a file is checked by path before use.
    Path(PathBuf),
}

/// Open the checkout at `tree`: it must be a real directory and, when the
/// coordinator recorded which directory it created there, that directory.
pub fn open_tree(tree: &Path) -> io::Result<TreeRoot> {
    if !DIR_HANDLES {
        return contained_tree(tree).map(TreeRoot::Path);
    }
    let handle = DirHandle::open(tree).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("{} is not a directory ({error})", tree.display()),
        )
    })?;
    let recorded =
        redirect_for(tree).and_then(|redirect| recorded_tree_identity(&redirect.git_dir));
    if recorded.is_some_and(|expected| expected != handle.identity) {
        return Err(io::Error::other(format!(
            "{} is not the directory the coordinator created",
            tree.display()
        )));
    }
    Ok(TreeRoot::Handle(handle))
}

impl TreeRoot {
    /// Write `<checkout>/<relative>`, creating the directories that lead to
    /// it. Whatever had the file's name is replaced, never written through.
    pub fn write(
        &self,
        relative: impl AsRef<Path>,
        contents: &[u8],
        executable: bool,
    ) -> io::Result<()> {
        let relative = relative.as_ref();
        match self {
            Self::Handle(dir) => dir.write_file_beneath(relative, contents, executable),
            Self::Path(root) => {
                nofollow::write_beneath_by_path(root, relative, contents, executable)
            }
        }
    }

    /// Replace the contents of the existing regular file
    /// `<checkout>/<relative>`, keeping its permissions.
    pub fn overwrite(&self, relative: impl AsRef<Path>, contents: &[u8]) -> io::Result<()> {
        let relative = relative.as_ref();
        match self {
            Self::Handle(dir) => dir.overwrite_file_beneath(relative, contents),
            Self::Path(root) => nofollow::overwrite_beneath_by_path(root, relative, contents),
        }
    }

    /// Create `<checkout>/<relative>`, which must not exist, open for
    /// reading and writing.
    pub fn create_new(&self, relative: impl AsRef<Path>) -> io::Result<fs::File> {
        let relative = relative.as_ref();
        match self {
            Self::Handle(dir) => dir.create_new_beneath(relative),
            Self::Path(root) => nofollow::create_new_beneath_by_path(root, relative),
        }
    }

    /// The contents of the regular file `<checkout>/<relative>`, at most
    /// `max` bytes. A symlink, FIFO or device is an error.
    pub fn read(&self, relative: impl AsRef<Path>, max: u64) -> io::Result<Vec<u8>> {
        let relative = relative.as_ref();
        match self {
            Self::Handle(dir) => dir.read_file_beneath(relative, max),
            Self::Path(root) => nofollow::read_beneath_by_path(root, relative, max),
        }
    }

    /// Remove `<checkout>/<relative>`, whatever it is.
    pub fn remove(&self, relative: impl AsRef<Path>) -> io::Result<()> {
        let relative = relative.as_ref();
        match self {
            Self::Handle(dir) => dir.remove_beneath(relative),
            Self::Path(root) => nofollow::remove_beneath_by_path(root, relative),
        }
    }

    /// Make sure `<checkout>/<relative>` is a real directory.
    pub fn ensure_dir(&self, relative: impl AsRef<Path>) -> io::Result<()> {
        let relative = relative.as_ref();
        match self {
            Self::Handle(dir) => dir.descend(relative, true).map(|_| ()),
            Self::Path(root) => nofollow::create_dir_beneath_by_path(root, relative),
        }
    }

    /// Classify `<checkout>/<relative>` without following symlinks on any component.
    pub fn entry_kind(&self, relative: impl AsRef<Path>) -> io::Result<nofollow::EntryKind> {
        let relative = relative.as_ref();
        if relative.as_os_str().is_empty() || relative == Path::new(".") {
            return Ok(nofollow::EntryKind::Dir);
        }
        if relative.is_absolute()
            || relative
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not inside the checkout", relative.display()),
            ));
        }
        match self {
            Self::Handle(dir) => {
                let (Some(parent), Some(name)) = (relative.parent(), relative.file_name()) else {
                    return Ok(nofollow::EntryKind::Dir);
                };
                dir.descend(parent, false)?.entry_kind_at(name)
            }
            Self::Path(root) => {
                let mut cur = root.to_path_buf();
                let mut kind = fs::symlink_metadata(&cur)?.file_type();
                for part in relative.components() {
                    let std::path::Component::Normal(name) = part else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "invalid relative path",
                        ));
                    };
                    if !kind.is_dir() {
                        return Err(io::Error::new(io::ErrorKind::NotFound, "not a directory"));
                    }
                    cur.push(name);
                    kind = fs::symlink_metadata(&cur)?.file_type();
                }
                Ok(if kind.is_dir() {
                    nofollow::EntryKind::Dir
                } else if kind.is_file() {
                    nofollow::EntryKind::File
                } else if kind.is_symlink() {
                    nofollow::EntryKind::Symlink
                } else {
                    nofollow::EntryKind::Other
                })
            }
        }
    }

    /// True if `<checkout>/<relative>` is a regular file (never a symlink).
    pub fn is_file(&self, relative: impl AsRef<Path>) -> bool {
        self.entry_kind(relative)
            .is_ok_and(|k| k == nofollow::EntryKind::File)
    }

    /// True if `<checkout>/<relative>` is a real directory (never a symlink).
    pub fn is_dir(&self, relative: impl AsRef<Path>) -> bool {
        self.entry_kind(relative)
            .is_ok_and(|k| k == nofollow::EntryKind::Dir)
    }

    /// List entry names inside the real directory `<checkout>/<relative>`.
    pub fn list_dir(&self, relative: impl AsRef<Path>) -> io::Result<Vec<std::ffi::OsString>> {
        let relative = relative.as_ref();
        match self {
            Self::Handle(dir) => {
                if relative.as_os_str().is_empty() || relative == Path::new(".") {
                    dir.list_names()
                } else {
                    dir.descend(relative, false)?.list_names()
                }
            }
            Self::Path(root) => {
                let mut cur = root.to_path_buf();
                if !fs::symlink_metadata(&cur)?.is_dir() {
                    return Err(io::Error::other("not a directory"));
                }
                for part in relative.components() {
                    let std::path::Component::Normal(name) = part else {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "invalid relative path",
                        ));
                    };
                    cur.push(name);
                    if !fs::symlink_metadata(&cur)?.is_dir() {
                        return Err(io::Error::other("not a directory"));
                    }
                }
                let mut names = Vec::new();
                for entry in fs::read_dir(&cur)? {
                    names.push(entry?.file_name());
                }
                Ok(names)
            }
        }
    }
}

/// [`TreeRoot::write`] for the checkout at `tree`.
pub fn write_tree_file(
    tree: &Path,
    relative: impl AsRef<Path>,
    contents: &[u8],
    executable: bool,
) -> io::Result<()> {
    open_tree(tree)?.write(relative, contents, executable)
}

/// [`TreeRoot::read`] for the checkout at `tree`.
pub fn read_tree_file(tree: &Path, relative: impl AsRef<Path>, max: u64) -> io::Result<Vec<u8>> {
    open_tree(tree)?.read(relative, max)
}

/// [`TreeRoot::remove`] for the checkout at `tree`.
pub fn remove_tree_entry(tree: &Path, relative: impl AsRef<Path>) -> io::Result<()> {
    open_tree(tree)?.remove(relative)
}

/// Point `cmd` (a Git process about to run in `dir`) at the shadow of `dir`.
pub fn apply_redirect(cmd: &mut Command, dir: &Path) {
    let Some(mut redirect) = redirect_for(dir) else {
        return;
    };
    match open_checkout(&redirect) {
        Ok(OpenCheckout::Handle(handle)) => {
            // The child starts somewhere that always exists, then changes
            // into the verified directory by descriptor.
            cmd.current_dir(&redirect.git_dir);
            handle.enter_in(cmd);
            redirect.work_tree = PathBuf::from(".");
        }
        Ok(OpenCheckout::Path(resolved)) => {
            cmd.current_dir(&resolved);
            redirect.work_tree = resolved;
        }
        Err(_) => {
            // The checkout was replaced (a symlink, another directory) or
            // removed. Git must not follow it: run where it can only fail.
            redirect.work_tree = redirect.git_dir.join("checkout-is-not-a-directory");
            cmd.current_dir(&redirect.git_dir);
        }
    }
    // The checkout may hold nested repositories with their own configuration:
    // never start a Git process inside one, and never follow a submodule.
    cmd.args([
        "-c",
        "diff.ignoreSubmodules=all",
        "-c",
        "submodule.recurse=false",
        "-c",
        "core.splitIndex=false",
        "-c",
        "gc.auto=0",
        "-c",
        "maintenance.auto=false",
    ]);
    let mut git_dir = std::ffi::OsString::from("--git-dir=");
    git_dir.push(&redirect.git_dir);
    let mut work_tree = std::ffi::OsString::from("--work-tree=");
    work_tree.push(&redirect.work_tree);
    cmd.arg(git_dir).arg(work_tree);
    if redirect.objects.is_dir() {
        cmd.env("GIT_OBJECT_DIRECTORY", &redirect.objects);
        // Objects a helper wrote through the Git directory itself stay
        // readable.
        let own = own_objects(&redirect.git_dir);
        if own.is_dir() && redirect.objects.canonicalize().ok().as_ref() != Some(&own) {
            cmd.env("GIT_ALTERNATE_OBJECT_DIRECTORIES", own);
        }
    }
    cmd.env("GIT_NO_LAZY_FETCH", "1");
}

/// Read a commit id a worker reported in `path`. `None` unless the file holds
/// exactly one full lowercase-hex object name.
pub fn read_reported_commit(path: &Path) -> Option<String> {
    let text = read_control_file(path)?;
    let value = text.trim();
    is_object_id(value).then(|| value.to_owned())
}

/// Create a fresh shadow for `tree` at commit `head`, replacing any earlier
/// one. `objects` is the run's shared object directory.
pub fn create(workspace: &Path, tree: &Path, objects: &Path, head: &str) -> io::Result<Redirect> {
    create_seeded(workspace, tree, objects, head, None)
}

/// [`create`], reusing the stat cache of `seed_index` when that index (kept
/// by the coordinator outside the checkout, for the same files) describes
/// `head`. Git then compares file stats instead of hashing every file.
pub fn create_seeded(
    workspace: &Path,
    tree: &Path,
    objects: &Path,
    head: &str,
    seed_index: Option<&Path>,
) -> io::Result<Redirect> {
    create_shadow(workspace, tree, objects, head, seed_index, false, true)
}

// The freshly initialized shadow normally has one Git-generated core
// section. Let Git handle templates or other layouts instead of parsing
// arbitrary config or re-encoding non-UTF8 paths.
fn set_core_bare_false(state: &Path, git_dir: &Path) -> io::Result<()> {
    let config = read_file_no_follow(&git_dir.join("config"))?;
    if let Some(updated) = std::str::from_utf8(&config)
        .ok()
        .and_then(rewrite_core_bare_false)
    {
        write_private_file(git_dir, "config", updated.as_bytes(), false)?;
    } else {
        checked(
            git_command(state)
                .arg("--git-dir")
                .arg(git_dir)
                .args(["config", "core.bare", "false"])
                .stdin(Stdio::null()),
            "configure coordinator Git directory",
        )?;
    }
    Ok(())
}

fn rewrite_core_bare_false(config: &str) -> Option<String> {
    const BARE: &str = "\tbare = true\n";
    let body = config.strip_prefix("[core]\n")?;
    if !body
        .lines()
        .all(|line| line.starts_with('\t') && !line.ends_with('\\'))
        || body.matches(BARE).count() != 1
        || body.to_ascii_lowercase().matches("bare").count() != 1
    {
        return None;
    }
    Some(config.replacen(BARE, "\tbare = false\n", 1))
}

fn create_shadow(
    workspace: &Path,
    tree: &Path,
    objects: &Path,
    head: &str,
    seed_index: Option<&Path>,
    gate_checkout: bool,
    populate_index: bool,
) -> io::Result<Redirect> {
    require_object_id(head, "shadow base")?;
    let state = ensure_state_dir(workspace)?;
    let git_dir = state.join(SHADOW);
    forget(workspace);
    remove_no_follow(&git_dir)?;
    // `git init` probes the filesystem (case folding, Unicode, file modes).
    checked(
        git_command(&state)
            .args(["init", "--quiet", "--bare", "--"])
            .arg(&git_dir)
            .stdin(Stdio::null()),
        "create coordinator Git directory",
    )?;
    // Flip `core.bare` in-process instead of spawning a second `git config`
    // process for every worker and gate checkout.
    set_core_bare_false(&state, &git_dir)?;
    fs::create_dir_all(git_dir.join("info"))?;
    // No trailing slash: a symlink planted at `.swarm` is ignored as well.
    fs::write(git_dir.join("info/exclude"), "/.swarm\n")?;
    if gate_checkout {
        // A checkout of the coordinator's own: its object directory *is* the
        // run's, as it was for a linked worktree of `objects.git`. Helpers
        // that name this Git directory in `GIT_DIR` (temporary indexes,
        // in-memory merges) then read and write the same objects as every
        // redirected process.
        remove_no_follow(&git_dir.join("objects"))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink(objects, git_dir.join("objects"))?;
        #[cfg(not(unix))]
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "coordinator checkouts need symbolic links",
        ));
    } else {
        // Readers that do not set GIT_OBJECT_DIRECTORY (a fetch from this
        // directory) still find every object.
        fs::create_dir_all(git_dir.join("objects/info"))?;
        fs::write(
            git_dir.join("objects/info/alternates"),
            format!("{}\n", objects.display()),
        )?;
    }
    fs::write(git_dir.join("HEAD"), format!("{head}\n"))?;
    record_tree_identity(&git_dir, tree)?;
    let redirect = Redirect {
        git_dir,
        work_tree: tree.to_path_buf(),
        objects: objects.to_path_buf(),
        gate_checkout,
    };
    register(redirect.clone());
    if populate_index {
        let seeded = seed_index.is_some_and(|index| {
            index.is_file()
                && fs::copy(index, redirect.git_dir.join("index")).is_ok()
                && git_command(tree)
                    .args(["diff-index", "--cached", "--quiet", head, "--"])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
        });
        if !seeded {
            let _ = fs::remove_file(redirect.git_dir.join("index"));
            git(tree, &["read-tree", head])?;
        }
        // Record file stats now so later status and add calls only hash edits.
        let _ = git_command(tree)
            .args(["update-index", "-q", "--refresh"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    Ok(redirect)
}

/// Create the checkout `tree` at commit `head` for running test code: the
/// integration checkout, a final-check or baseline checkout.
///
/// Its Git directory is a shadow under `<parent>/coordinator/`, outside the
/// tree the tests run in, and writes objects into `objects`. Whatever the
/// tests do to the tree, including to `<tree>/.git`, no Git process of the
/// coordinator reads configuration, hooks, attributes, refs, `HEAD` or an
/// index from it. `<tree>/.git` is only a stand-in for the tests' own
/// read-only queries, with no pointer to another repository's Git
/// directory (see [`prepare_gate_checkout`]).
pub fn create_checkout(tree: &Path, objects: &Path, head: &str) -> io::Result<()> {
    require_object_id(head, "checkout commit")?;
    fs::create_dir_all(tree)?;
    let redirect = create_shadow(
        checkout_workspace(tree),
        tree,
        objects,
        head,
        None,
        true,
        false,
    )?;
    git(tree, &["reset", "--hard", "--quiet", head])?;
    write_stand_in_git(&redirect)
}

/// Give an existing checkout (a gate lane seeded from a clone or a
/// checkpoint) a coordinator Git directory at `head`, like [`create`].
pub fn shadow_checkout(tree: &Path, objects: &Path, head: &str) -> io::Result<()> {
    create_shadow(
        checkout_workspace(tree),
        tree,
        objects,
        head,
        None,
        false,
        true,
    )
    .map(|_| ())
}

/// The object directory a Git process started inside `git_dir` writes to.
fn own_objects(git_dir: &Path) -> PathBuf {
    let objects = git_dir.join("objects");
    objects.canonicalize().unwrap_or(objects)
}

/// Redirect Git for `tree` to `git_dir`, a Git directory the coordinator
/// already keeps outside the tree (a persistent slot's). `objects`, when
/// given, receives new objects instead of `git_dir`'s own object store.
pub fn adopt_checkout(tree: &Path, git_dir: &Path, objects: Option<&Path>) -> io::Result<()> {
    if !shadow_ready(git_dir) {
        return Err(io::Error::other(format!(
            "{} has no coordinator Git directory",
            tree.display()
        )));
    }
    record_tree_identity(git_dir, tree)?;
    let redirect = Redirect {
        git_dir: git_dir.to_path_buf(),
        work_tree: tree.to_path_buf(),
        objects: objects.map(Path::to_path_buf).unwrap_or_default(),
        gate_checkout: true,
    };
    register(redirect);
    Ok(())
}

fn resolve_objects_dir(repo: &Path, raw_common: &str) -> io::Result<PathBuf> {
    let raw = PathBuf::from(raw_common);
    let common = if raw.is_absolute() {
        raw
    } else {
        repo.join(raw)
    };
    common.join("objects").canonicalize()
}

/// The object directory of the repository at `repo` (a checkout or a bare
/// repository the coordinator trusts, such as the user's own).
pub fn repository_objects(repo: &Path) -> io::Result<PathBuf> {
    resolve_objects_dir(repo, &git(repo, &["rev-parse", "--git-common-dir"])?)
}

fn repository_objects_and_commit(
    repo: &Path,
    rev: &str,
    what: &str,
) -> io::Result<(PathBuf, String)> {
    let output = git(
        repo,
        &[
            "rev-parse",
            "--git-common-dir",
            "--verify",
            "--end-of-options",
            &format!("{rev}^{{commit}}"),
        ],
    )?;
    let (raw_common, commit) = output.rsplit_once('\n').ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unexpected git rev-parse output for {what}: {output:?}"),
        )
    })?;
    require_object_id(commit, what)?;
    let objects = resolve_objects_dir(repo, raw_common)?;
    Ok((objects, commit.to_owned()))
}

/// Check out `commit` of the trusted repository `repo` at `tree`, to run a
/// final check or a baseline check there.
///
/// This is deliberately not `git worktree add`: a linked worktree's `.git`
/// names the repository's Git directory, so test code running in it could
/// find and rewrite that repository's `config`, and the coordinator would
/// read it with the next Git command it runs there. The checkout made here
/// has a coordinator-owned Git directory outside the tree that only shares
/// the repository's object store; commits made in it (a merge to verify)
/// are written to that store. The repository's local Git configuration is
/// not applied to the checkout.
pub fn create_detached_checkout(repo: &Path, tree: &Path, commit: &str) -> io::Result<()> {
    let (objects, commit) = repository_objects_and_commit(repo, commit, "checkout commit")?;
    create_checkout(tree, &objects, &commit)
}

/// Create a lazy / sparse checkout of `commit` from `repo` at `tree`, keeping
/// `.git` outside the tree and materializing only `sparse_cones` (plus root
/// manifests) when provided so 20–100+ concurrent workers stay lightweight.
#[allow(dead_code)]
pub fn create_lazy_checkout(
    repo: &Path,
    tree: &Path,
    commit: &str,
    sparse_cones: Option<&[String]>,
) -> io::Result<()> {
    let (objects, commit) = repository_objects_and_commit(repo, commit, "lazy checkout commit")?;
    fs::create_dir_all(tree)?;
    let redirect = create_shadow(
        checkout_workspace(tree),
        tree,
        &objects,
        &commit,
        None,
        true,
        true,
    )?;
    if let Some(cones) = sparse_cones.filter(|c| !c.is_empty()) {
        let mut args = vec!["sparse-checkout", "set", "--cone", "--"];
        for c in cones {
            args.push(c.as_str());
        }
        let _ = git(tree, &args);
    }
    git(tree, &["reset", "--hard", "--quiet", &commit])?;
    write_stand_in_git(&redirect)
}

/// Remove a checkout made with [`create_checkout`] or
/// [`create_detached_checkout`], and its coordinator state.
pub fn remove_checkout(tree: &Path) -> io::Result<()> {
    discard_checkout(tree);
    remove_no_follow(tree)
}

/// Forget and delete the coordinator state of a checkout made with
/// [`create_checkout`] or [`shadow_checkout`].
pub fn discard_checkout(tree: &Path) {
    let workspace = checkout_workspace(tree);
    let _ = discard(workspace);
    forget_tree(tree);
    let _ = fs::remove_dir(state_dir(workspace));
}

/// Where to fetch from to read what was committed in the checkout `tree`:
/// the coordinator's Git directory for it. A fetch that names the tree
/// itself would start `git upload-pack` inside `<tree>/.git`.
pub fn fetch_source(tree: &Path) -> PathBuf {
    redirect_for(tree).map_or_else(|| tree.to_path_buf(), |redirect| redirect.git_dir)
}

/// Called before the coordinator starts a gate command in `dir`: when `dir`
/// is a gate checkout, rewrite its `.git` stand-in from the coordinator's own
/// state, so the tests see the commit under test and nothing an earlier test
/// left in `.git` carries over.
pub fn prepare_gate_checkout(dir: &Path) {
    if let Some(redirect) = redirect_for(dir).filter(|redirect| redirect.gate_checkout) {
        let _ = write_stand_in_git(&redirect);
    }
}

/// Rewrite `<tree>/.git` as a minimal repository for read-only queries by
/// test code: `HEAD` at the coordinator's commit, a copy of the coordinator's
/// index, and the object directories as alternates. It has no `gitdir:` or
/// `commondir` pointer, no remote and no ref, and the coordinator never
/// reads it.
fn write_stand_in_git(redirect: &Redirect) -> io::Result<()> {
    let tree = &redirect.work_tree;
    // Test code ran in this checkout and may have left a process behind:
    // every file below is written through the verified checkout, so a `.git`
    // (or a checkout) swapped for a symlink in the middle of this cannot
    // send `config`, `HEAD` or the index anywhere else.
    let checkout = open_tree(tree)?;
    checkout.remove(".git")?;
    let head = match shadow_head(redirect) {
        Some(head) => head,
        None => git(tree, &["rev-parse", "--verify", "HEAD^{commit}"])?,
    };
    require_object_id(&head, "checkout head")?;
    checkout.ensure_dir(".git/refs")?;
    // The coordinator's own `git init` wrote this file for this filesystem.
    let config = fs::read_to_string(redirect.git_dir.join("config")).unwrap_or_else(|_| {
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n".to_owned()
    });
    checkout.write(".git/config", config.as_bytes(), false)?;
    let mut alternates = String::new();
    let mut add = |dir: &Path| {
        let line = format!("{}\n", dir.display());
        if dir.is_dir() && !alternates.contains(&line) {
            alternates.push_str(&line);
        }
    };
    let shared = redirect.objects.canonicalize();
    add(shared.as_deref().unwrap_or(&redirect.objects));
    add(&own_objects(&redirect.git_dir));
    let inherited =
        fs::read_to_string(redirect.git_dir.join("objects/info/alternates")).unwrap_or_default();
    for line in inherited.lines().filter(|line| !line.trim().is_empty()) {
        add(Path::new(line.trim()));
    }
    checkout.write(".git/objects/info/alternates", alternates.as_bytes(), false)?;
    checkout.write(".git/HEAD", format!("{head}\n").as_bytes(), false)?;
    let index = redirect.git_dir.join("index");
    if index.is_file() {
        checkout.write(".git/index", &fs::read(index)?, false)?;
    }
    Ok(())
}

/// The shadow for `tree`, created at `head` if the checkout has none yet.
pub fn ensure(workspace: &Path, tree: &Path, head: &str) -> io::Result<Redirect> {
    let git_dir = shadow_dir(workspace);
    if shadow_ready(&git_dir) {
        let redirect = Redirect {
            git_dir,
            work_tree: tree.to_path_buf(),
            objects: run_objects(workspace),
            gate_checkout: false,
        };
        register(redirect.clone());
        return Ok(redirect);
    }
    let objects = run_objects(workspace);
    if !objects.is_dir() {
        return Err(io::Error::other(format!(
            "no run object store beside {}",
            workspace.display()
        )));
    }
    create(workspace, tree, &objects, head)
}

/// Stop redirecting every checkout that used the shadow of `workspace`.
pub fn forget(workspace: &Path) {
    let git_dir = shadow_dir(workspace);
    registry()
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .retain(|_, redirect| redirect.git_dir != git_dir);
}

/// Stop redirecting `tree` (a persistent slot handed back to the pool).
pub fn forget_tree(tree: &Path) {
    let key = registry_key(tree);
    let mut entries = registry().lock().unwrap_or_else(|p| p.into_inner());
    let original = entries
        .get(tree)
        .or_else(|| entries.get(key.as_ref()?))
        .map(|r| r.work_tree.clone());
    if let Some(original) = original {
        entries.retain(|_, r| r.work_tree != original);
    }
}

/// Delete the shadow of `workspace` before its checkout is rebuilt.
pub fn discard(workspace: &Path) -> io::Result<()> {
    forget(workspace);
    remove_no_follow(&shadow_dir(workspace))?;
    remove_no_follow(&state_dir(workspace).join(IMPORT))
}

/// The commit the worker's own `.git/HEAD` names, read as plain data.
/// `None` when it is not a full object name (or a loose ref holding one).
pub fn read_worker_head(tree: &Path) -> Option<String> {
    // The worker's `.git` is read as data, through the checkout: no symlink
    // in it is followed.
    let checkout = open_tree(tree).ok()?;
    let read = |relative: &Path| String::from_utf8(checkout.read(relative, 4096).ok()?).ok();
    let text = read(Path::new(".git/HEAD"))?;
    let value = text.trim();
    if is_object_id(value) {
        return Some(value.to_owned());
    }
    let name = value.strip_prefix("ref: ")?.trim();
    let safe = name.starts_with("refs/")
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.' | b'+'));
    if !safe {
        return None;
    }
    let commit = read(&Path::new(".git").join(name))?;
    let commit = commit.trim();
    is_object_id(commit).then(|| commit.to_owned())
}

fn shadow_head(redirect: &Redirect) -> Option<String> {
    read_reported_commit(&redirect.git_dir.join("HEAD"))
}

fn has_commit(repo: &Path, commit: &str) -> bool {
    is_object_id(commit)
        && git_command(repo)
            .args(["cat-file", "-e", &format!("{commit}^{{commit}}")])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
}

/// Replace the worker's own `.git` with a fresh repository at `head` that
/// mirrors the shadow's index, so the next agent to work in the checkout (a
/// repair runner) starts from Git state the previous agent could not shape.
pub fn rekey_worker_git(tree: &Path, head: &str, alternates: &[PathBuf]) -> io::Result<()> {
    require_object_id(head, "checkout head")?;
    let redirect = redirect_for(tree)
        .ok_or_else(|| io::Error::other("worker checkout has no coordinator Git directory"))?;
    // An agent or test code ran in this checkout. It is opened and verified
    // once; `git init` then runs inside the open directory and every file is
    // written through it, so nothing swapped in afterwards is followed.
    let checkout = open_tree(tree)?;
    checkout.remove(".git")?;
    let state = redirect
        .git_dir
        .parent()
        .unwrap_or(&redirect.git_dir)
        .to_path_buf();
    let mut init = git_command(&state);
    init.args(["init", "--quiet", "--"]).stdin(Stdio::null());
    match &checkout {
        TreeRoot::Handle(dir) => {
            dir.try_clone()?.enter_in(&mut init);
            init.arg(".");
        }
        TreeRoot::Path(resolved) => {
            init.arg(resolved);
        }
    }
    checked(&mut init, "recreate worker repository")?;
    if checkout.read(".git/HEAD", 4096).is_err() {
        return Err(io::Error::other("worker repository was not recreated"));
    }
    let mut lines = String::new();
    for dir in std::iter::once(&redirect.objects).chain(alternates) {
        lines.push_str(&format!("{}\n", dir.display()));
    }
    checkout.write(".git/objects/info/alternates", lines.as_bytes(), false)?;
    checkout.write(".git/info/exclude", b".swarm/\n", false)?;
    checkout.write(".git/HEAD", format!("{head}\n").as_bytes(), false)?;
    let index = redirect.git_dir.join("index");
    if index.is_file() {
        checkout.write(".git/index", &fs::read(index)?, false)?;
    }
    Ok(())
}

// Only object data gets a name in the import repository. In particular,
// never copy refs, alternates, pack metadata or any worker-selected paths.
fn import_object_path(path: &Path) -> bool {
    let Some((dir, file)) = path.to_str().and_then(|p| p.split_once('/')) else {
        return false;
    };
    if dir == "pack" {
        return file
            .strip_prefix("pack-")
            .and_then(|name| name.rsplit_once('.'))
            .is_some_and(|(id, ext)| is_object_id(id) && matches!(ext, "pack" | "idx"));
    }
    dir.len() == 2 && is_object_id(&format!("{dir}{file}"))
}

fn snapshot_git_data(
    dir: &DirHandle,
    relative: &Path,
    destination: &Path,
    allowed: &[String],
) -> io::Result<()> {
    use nofollow::EntryKind;
    if relative.components().count() > 64 {
        return Err(io::Error::other(format!(
            "worker .git path too deep: {}",
            relative.display()
        )));
    }
    for name in dir.list_names()? {
        let path = relative.join(&name);
        let invalid = || io::Error::other(format!("unsafe worker .git/{}", path.display()));
        match dir.entry_kind_at(&name)? {
            EntryKind::Dir => {
                if matches!(
                    path.to_str(),
                    Some("objects/info/alternates" | "objects/info/http-alternates" | "commondir")
                ) {
                    return Err(invalid());
                }
                if !relative.as_os_str().is_empty() || name == "refs" || name == "objects" {
                    snapshot_git_data(&dir.open_dir_at(&name)?, &path, destination, allowed)?;
                } else if name == "HEAD" || name == "packed-refs" {
                    return Err(invalid());
                }
            }
            EntryKind::File => {
                if path == Path::new("objects/info/alternates") {
                    // Normal worker clones name the run and source stores.
                    // Validate as data only. Git receives neither these bytes
                    // nor a path back to the worker's object directory.
                    let data = dir.read_file_at(&name, 1024 * 1024)?;
                    let text = std::str::from_utf8(&data).map_err(|_| invalid())?;
                    if text.lines().any(|line| !allowed.iter().any(|a| a == line)) {
                        return Err(invalid());
                    }
                } else if matches!(
                    path.to_str(),
                    Some("objects/info/http-alternates" | "commondir" | "refs" | "objects")
                ) {
                    return Err(invalid());
                } else if let Ok(object) = path.strip_prefix("objects") {
                    if import_object_path(object) {
                        let mut source = dir.open_file_at(&name)?;
                        let target = destination.join(object);
                        fs::create_dir_all(target.parent().unwrap())?;
                        let mut copy = fs::File::create_new(target)?;
                        io::copy(&mut source, &mut copy)?;
                    }
                }
            }
            _ => return Err(invalid()),
        }
    }
    Ok(())
}

/// Fetch only from a coordinator-owned snapshot. Descriptor-relative opens
/// protect the copy from concurrent swaps, and subsequent edits in the worker
/// cannot change what upload-pack sees.
pub fn import_worker_commit(
    repo: &Path,
    workspace: &Path,
    tree: &Path,
    commit: &str,
) -> io::Result<()> {
    require_object_id(commit, "worker commit")?;
    if has_commit(repo, commit) {
        return Ok(());
    }
    let TreeRoot::Handle(root) = open_tree(tree)? else {
        return Err(io::Error::other("worker import requires directory handles"));
    };
    let worker_git = root.open_dir_at(".git")?;
    let state = ensure_state_dir(workspace)?;
    let import = state.join(IMPORT);
    remove_no_follow(&import)?;
    checked(
        git_command(&state)
            .args(["init", "--quiet", "--bare", "--"])
            .arg(&import)
            .stdin(Stdio::null()),
        "create import repository",
    )?;
    let fetched = (|| -> io::Result<()> {
        let objects = run_objects(workspace);
        let destination = import.join("objects");
        let mut allowed = Vec::new();
        if real_dir(&objects) {
            allowed.push(objects.display().to_string());
            match read_text_no_follow(&objects.join("info/alternates")) {
                Ok(text) => allowed.extend(text.lines().map(str::to_owned)),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(err),
            }
            fs::create_dir_all(destination.join("info"))?;
            fs::write(
                destination.join("info/alternates"),
                format!("{}\n", objects.display()),
            )?;
        }
        snapshot_git_data(&worker_git, Path::new(""), &destination, &allowed)?;
        fs::create_dir_all(import.join("refs/swarm"))?;
        fs::write(import.join("refs/swarm/import"), format!("{commit}\n"))?;
        checked(
            git_command(repo)
                .env("GIT_NO_LAZY_FETCH", "1")
                .args([
                    "-c",
                    "fetch.fsckObjects=true",
                    "fetch",
                    "--no-tags",
                    "--no-write-fetch-head",
                    "--no-auto-maintenance",
                    "--no-recurse-submodules",
                    "--",
                ])
                .arg(&import)
                .arg("refs/swarm/import")
                .stdin(Stdio::null()),
            "import worker commit",
        )?;
        Ok(())
    })();
    let _ = remove_no_follow(&import);
    fetched?;
    if has_commit(repo, commit) {
        Ok(())
    } else {
        Err(io::Error::other("imported object is not a commit"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use swarm_workspace::nofollow::create_private_dir;

    fn temp(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!(
            "swarm-worker-git-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir.canonicalize().unwrap()
    }

    #[test]
    fn object_ids_are_full_lowercase_hex_only() {
        assert!(is_object_id(&"a".repeat(40)));
        assert!(is_object_id(&"0123456789abcdef".repeat(4)));
        for bad in [
            "",
            "HEAD",
            "abc123",
            "--output=/tmp/x",
            &"A".repeat(40),
            &"g".repeat(40),
            &format!("{}^", "a".repeat(39)),
            &format!("-{}", "a".repeat(39)),
            &"a".repeat(41),
        ] {
            assert!(!is_object_id(bad), "{bad:?}");
            assert!(require_object_id(bad, "value").is_err());
        }
    }

    #[test]
    fn state_lives_beside_the_agent_directory() {
        assert_eq!(
            state_dir(Path::new("/runs/r1/agent-3")),
            PathBuf::from("/runs/r1/coordinator/agent-3")
        );
        assert_eq!(
            shadow_dir(Path::new("/runs/r1/agent-3")),
            PathBuf::from("/runs/r1/coordinator/agent-3/shadow.git")
        );
        assert_eq!(redirect_for(Path::new("/runs/r1/agent-3/tree")), None);
    }

    #[cfg(unix)]
    #[test]
    fn private_writes_never_follow_symlinks() {
        let root = temp("private");
        let victim = root.join("victim.txt");
        fs::write(&victim, "keep me\n").unwrap();
        let dir = root.join("dot-swarm");
        create_private_dir(&dir).unwrap();

        // A symlink planted at the file is replaced, not written through.
        std::os::unix::fs::symlink(&victim, dir.join("notice")).unwrap();
        write_private_file(&dir, "notice", b"notice\n", false).unwrap();
        assert_eq!(fs::read_to_string(&victim).unwrap(), "keep me\n");
        assert_eq!(fs::read_to_string(dir.join("notice")).unwrap(), "notice\n");
        assert!(!fs::symlink_metadata(dir.join("notice"))
            .unwrap()
            .file_type()
            .is_symlink());

        // A symlink planted at the directory is refused.
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        let linked = root.join("linked");
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        assert!(create_private_dir(&linked).is_err());
        assert!(write_private_file(&linked, "land", b"x", true).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        // Removing a planted symlink leaves its target alone.
        remove_no_follow(&linked).unwrap();
        assert!(outside.is_dir());
        assert!(write_private_file(&dir, "../escape", b"x", false).is_err());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn control_files_are_read_only_when_regular_and_small() {
        let root = temp("control");
        let good = "b".repeat(40);
        fs::write(root.join("land-base"), format!("{good}\n")).unwrap();
        assert_eq!(
            read_reported_commit(&root.join("land-base")).as_deref(),
            Some(good.as_str())
        );
        fs::write(root.join("bad"), "--output=/tmp/owned\n").unwrap();
        assert_eq!(read_reported_commit(&root.join("bad")), None);
        fs::write(root.join("huge"), "a".repeat(10_000)).unwrap();
        assert_eq!(read_control_file(&root.join("huge")), None);
        std::os::unix::fs::symlink(root.join("land-base"), root.join("link")).unwrap();
        assert_eq!(read_control_file(&root.join("link")), None);
        assert_eq!(read_control_file(&root.join("missing")), None);
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn git_never_follows_a_checkout_that_became_a_symlink() {
        let root = temp("swapped-tree");
        let run = root.join("run");
        let workspace = run.join("agent-1");
        let tree = workspace.join("tree");
        fs::create_dir_all(&tree).unwrap();
        let objects_repo = run.join("objects.git");
        checked(
            git_command(&run)
                .args(["init", "--quiet", "--bare"])
                .arg(&objects_repo),
            "init",
        )
        .unwrap();
        fs::write(tree.join("tracked.txt"), "tracked\n").unwrap();
        let empty = git(
            &objects_repo,
            &["hash-object", "-t", "tree", "-w", "/dev/null"],
        )
        .unwrap();
        let head = git(&objects_repo, &["commit-tree", &empty, "-m", "base"]).unwrap();
        create(&workspace, &tree, &objects_repo.join("objects"), &head).unwrap();
        assert_eq!(contained_tree(&tree).unwrap(), tree);
        assert!(git(&tree, &["status", "--porcelain"])
            .unwrap()
            .contains("tracked.txt"));

        // The worker swaps its checkout for a link to somebody else's files.
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precious.txt"), "precious\n").unwrap();
        fs::rename(&tree, workspace.join("tree.real")).unwrap();
        std::os::unix::fs::symlink(&outside, &tree).unwrap();

        assert!(contained_tree(&tree).is_err());
        // Each of these would list, stage or delete the outside files.
        assert!(!git(&tree, &["status", "--porcelain"])
            .unwrap_or_default()
            .contains("precious"));
        assert!(git(&tree, &["add", "--all"]).is_err());
        assert!(git(&tree, &["clean", "-ffdx"]).is_err());
        assert_eq!(
            fs::read_to_string(outside.join("precious.txt")).unwrap(),
            "precious\n"
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        discard(&workspace).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    /// A run directory with one agent checkout holding `tracked.txt`, and a
    /// directory outside it holding `precious.txt`.
    #[cfg(unix)]
    fn checkout_and_outside(tag: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let root = temp(tag);
        let run = root.join("run");
        let workspace = run.join("agent-1");
        let tree = workspace.join("tree");
        fs::create_dir_all(&tree).unwrap();
        let objects_repo = run.join("objects.git");
        checked(
            git_command(&run)
                .args(["init", "--quiet", "--bare"])
                .arg(&objects_repo),
            "init",
        )
        .unwrap();
        fs::write(tree.join("tracked.txt"), "tracked\n").unwrap();
        let empty = git(
            &objects_repo,
            &["hash-object", "-t", "tree", "-w", "/dev/null"],
        )
        .unwrap();
        let head = git(&objects_repo, &["commit-tree", &empty, "-m", "base"]).unwrap();
        create(&workspace, &tree, &objects_repo.join("objects"), &head).unwrap();
        let outside = root.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precious.txt"), "precious\n").unwrap();
        (root, workspace, tree, outside)
    }

    #[test]
    fn p1_isolation_import_rejects_links_and_foreign_alternates_then_accepts_commit() {
        use std::os::unix::fs::symlink;
        let (root, workspace, tree, outside) = checkout_and_outside("import");
        let repo = root.join("run/objects.git");
        let base = shadow_head(&redirect_for(&tree).unwrap()).unwrap();
        let objects = run_objects(&workspace);
        // Prepare the commit in a trusted fixture before handing it to the worker.
        let fixture = root.join("fixture.git");
        fs::create_dir(&fixture).unwrap();
        git(&fixture, &["init", "--quiet", "--bare"]).unwrap();
        let trusted = format!("{}\n", objects.display());
        fs::write(fixture.join("objects/info/alternates"), &trusted).unwrap();
        let empty = git(&fixture, &["rev-parse", &format!("{base}^{{tree}}")]).unwrap();
        let commit = git(
            &fixture,
            &["commit-tree", &empty, "-p", &base, "-m", "worker"],
        )
        .unwrap();
        fs::write(fixture.join("refs/heads/work"), format!("{commit}\n")).unwrap();
        fs::write(fixture.join("HEAD"), "ref: refs/heads/work\n").unwrap();
        let dot_git = tree.join(".git");
        fs::rename(fixture, &dot_git).unwrap();
        let checkout = open_tree(&tree).unwrap();
        let import = || import_worker_commit(&repo, &workspace, &tree, &commit);
        let alternates = ".git/objects/info/alternates";
        checkout
            .overwrite(
                alternates,
                format!("{trusted}{}\n", outside.display()).as_bytes(),
            )
            .unwrap();
        assert!(import().is_err());
        checkout.overwrite(alternates, trusted.as_bytes()).unwrap();

        let loose = format!("objects/{}/{}", &commit[..2], &commit[2..]);
        for relative in [
            loose.as_str(),
            "objects/info/alternates",
            "refs/heads/work",
            "refs/heads",
            "objects/info",
            "objects/pack",
            "objects",
            "HEAD",
        ] {
            let original = dot_git.join(relative);
            let saved = outside.join("saved");
            fs::rename(&original, &saved).unwrap();
            symlink(&saved, &original).unwrap();
            assert!(import().is_err(), "accepted linked {relative}");
            fs::remove_file(&original).unwrap();
            fs::rename(saved, original).unwrap();
        }
        assert!(!has_commit(&repo, &commit));
        assert_eq!(read_worker_head(&tree).as_ref(), Some(&commit));
        import().unwrap();
        assert!(has_commit(&repo, &commit));
        discard(&workspace).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn p1_isolation_snapshot_survives_object_replacement() {
        let (root, workspace, tree, outside) = checkout_and_outside("snapshot");
        let checkout = open_tree(&tree).unwrap();
        let object = format!("objects/ab/{}", "c".repeat(38));
        let relative = Path::new(".git").join(&object);
        checkout.write(&relative, b"before", false).unwrap();
        let TreeRoot::Handle(handle) = &checkout else {
            panic!("expected directory handles")
        };
        let git_dir = handle.open_dir_at(".git").unwrap();
        snapshot_git_data(&git_dir, Path::new(""), &outside, &[]).unwrap();
        checkout.overwrite(&relative, b"after").unwrap();
        checkout.remove(".git/objects").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join(".git/objects")).unwrap();
        assert_eq!(
            fs::read(outside.join(object.strip_prefix("objects/").unwrap())).unwrap(),
            b"before"
        );
        discard(&workspace).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn p1_isolation_slot_aliases_keep_swapped_tree_protection() {
        let (root, workspace, tree, outside) = checkout_and_outside("slot-alias");
        let mut redirect = redirect_for(&tree).unwrap();
        forget_tree(&tree);
        let slot = root.join("slot");
        fs::create_dir(&slot).unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&slot, &alias).unwrap();
        let real = slot.join("tree");
        fs::rename(tree, &real).unwrap();
        redirect.work_tree = alias.join("tree");
        register(redirect.clone());
        assert_eq!(redirect_for(&real), Some(redirect.clone()));
        fs::rename(&real, slot.join("saved")).unwrap();
        std::os::unix::fs::symlink(outside, &real).unwrap();
        assert!(open_checkout(&redirect_for(&real).unwrap()).is_err());
        forget_tree(&real);
        assert!(redirect_for(&redirect.work_tree).is_none());
        discard(&workspace).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    /// The window `contained_tree` alone leaves open: the path is checked,
    /// then swapped, then used. The Git process is handed the directory that
    /// was checked, so it still works on the worker's own files.
    #[cfg(unix)]
    #[test]
    fn a_checkout_swapped_after_the_check_does_not_redirect_git() {
        if !DIR_HANDLES {
            return;
        }
        let (root, workspace, tree, outside) = checkout_and_outside("swap-after-check");

        // Each command is built (the checkout is verified and opened) before
        // the swap and started after it.
        let mut status = git_command(&tree);
        status.args(["status", "--porcelain", "--untracked-files=all"]);
        let mut add = git_command(&tree);
        add.args(["add", "--all"]);
        let mut clean = git_command(&tree);
        clean.args(["clean", "-ffdx"]);
        fs::rename(&tree, workspace.join("tree.real")).unwrap();
        std::os::unix::fs::symlink(&outside, &tree).unwrap();

        let listed = String::from_utf8(checked(&mut status, "status").unwrap().stdout).unwrap();
        assert!(listed.contains("tracked.txt"), "{listed}");
        assert!(!listed.contains("precious"), "{listed}");
        checked(&mut add, "add").unwrap();
        let staged = git(&workspace.join("tree.real"), &["status"]).unwrap_or_default();
        assert!(!staged.contains("precious"), "{staged}");
        let _ = clean.output();
        assert_eq!(
            fs::read_to_string(outside.join("precious.txt")).unwrap(),
            "precious\n"
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        discard(&workspace).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    /// A real directory moved into the checkout's place passes every check
    /// of the path. Only its device and inode say it is not the directory
    /// the coordinator created.
    #[cfg(unix)]
    #[test]
    fn another_directory_renamed_into_place_is_refused() {
        if !DIR_HANDLES {
            return;
        }
        let (root, workspace, tree, outside) = checkout_and_outside("renamed-into-place");
        fs::rename(&tree, workspace.join("tree.real")).unwrap();
        fs::rename(&outside, &tree).unwrap();

        // The path alone looks fine.
        assert_eq!(contained_tree(&tree).unwrap(), tree);
        assert!(
            !git(&tree, &["status", "--porcelain", "--untracked-files=all"])
                .unwrap_or_default()
                .contains("precious")
        );
        assert!(git(&tree, &["add", "--all"]).is_err());
        assert!(git(&tree, &["clean", "-ffdx"]).is_err());
        assert_eq!(
            fs::read_to_string(tree.join("precious.txt")).unwrap(),
            "precious\n"
        );
        assert_eq!(fs::read_dir(&tree).unwrap().count(), 1);

        // Putting the coordinator's own directory back makes it usable again.
        fs::rename(&tree, &outside).unwrap();
        fs::rename(workspace.join("tree.real"), &tree).unwrap();
        assert!(git(&tree, &["status", "--porcelain"])
            .unwrap()
            .contains("tracked.txt"));
        discard(&workspace).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    /// Helper scripts, notices and control files inside a checkout
    /// (`.swarm/land`, `.swarm/notes`, `.swarm/spawn`) are reached
    /// through the checkout the coordinator created. A `.swarm` that became
    /// a symlink, or a checkout that became another directory, never sends a
    /// read, a write or a removal outside it.
    #[cfg(unix)]
    #[test]
    fn files_inside_a_checkout_are_never_reached_through_a_swapped_directory() {
        let (root, workspace, tree, outside) = checkout_and_outside("tree-files");
        fs::write(outside.join("land"), "precious\n").unwrap();
        let untouched = |outside: &Path| {
            assert_eq!(
                fs::read_to_string(outside.join("land")).unwrap(),
                "precious\n"
            );
            assert_eq!(
                fs::read_to_string(outside.join("precious.txt")).unwrap(),
                "precious\n"
            );
            assert_eq!(fs::read_dir(outside).unwrap().count(), 2);
        };

        // The ordinary case.
        write_tree_file(&tree, ".swarm/land", b"#!/bin/sh\n", true).unwrap();
        assert_eq!(
            read_tree_file(&tree, ".swarm/land", 100).unwrap(),
            b"#!/bin/sh\n"
        );
        remove_tree_entry(&tree, ".swarm/land").unwrap();
        assert!(!tree.join(".swarm/land").exists());

        // The worker replaces `.swarm` with a symlink to a directory that
        // holds a file of the same name.
        fs::remove_dir_all(tree.join(".swarm")).unwrap();
        std::os::unix::fs::symlink(&outside, tree.join(".swarm")).unwrap();
        assert!(write_tree_file(&tree, ".swarm/land", b"hijacked\n", true).is_err());
        assert!(write_tree_file(&tree, ".swarm/notes", b"notice\n", false).is_err());
        assert!(read_tree_file(&tree, ".swarm/land", 100).is_err());
        assert!(remove_tree_entry(&tree, ".swarm/land").is_err());
        assert!(open_tree(&tree)
            .unwrap()
            .create_new(".swarm/check.log")
            .is_err());
        assert!(open_tree(&tree).unwrap().ensure_dir(".swarm").is_err());
        untouched(&outside);
        // Removing `.swarm` itself removes the link, not what it points to.
        remove_tree_entry(&tree, ".swarm").unwrap();
        assert!(fs::symlink_metadata(tree.join(".swarm")).is_err());
        untouched(&outside);
        write_tree_file(&tree, ".swarm/land", b"#!/bin/sh\n", true).unwrap();

        // A file of the checkout replaced by a symlink is not read through,
        // and writing it replaces the link.
        std::os::unix::fs::symlink(outside.join("land"), tree.join(".swarm/spawn")).unwrap();
        assert!(read_tree_file(&tree, ".swarm/spawn", 100).is_err());
        write_tree_file(&tree, ".swarm/spawn", b"mine\n", false).unwrap();
        assert!(fs::symlink_metadata(tree.join(".swarm/spawn"))
            .unwrap()
            .is_file());
        untouched(&outside);

        if DIR_HANDLES {
            // A handle opened before the checkout is swapped keeps working
            // in the real checkout.
            let opened = open_tree(&tree).unwrap();
            fs::rename(&tree, workspace.join("tree.real")).unwrap();
            std::os::unix::fs::symlink(&outside, &tree).unwrap();
            opened.write(".swarm/notes", b"notice\n", false).unwrap();
            assert_eq!(
                fs::read_to_string(workspace.join("tree.real/.swarm/notes")).unwrap(),
                "notice\n"
            );
            // Opened after the swap, the symlink is refused.
            assert!(open_tree(&tree).is_err());
            assert!(write_tree_file(&tree, ".swarm/land", b"hijacked\n", true).is_err());
            untouched(&outside);

            // Another real directory renamed into place is not the checkout
            // the coordinator created.
            fs::remove_file(&tree).unwrap();
            fs::rename(&outside, &tree).unwrap();
            let refused = write_tree_file(&tree, ".swarm/land", b"hijacked\n", true).unwrap_err();
            assert!(
                refused.to_string().contains("not the directory"),
                "{refused}"
            );
            assert!(read_tree_file(&tree, "land", 100).is_err());
            assert!(remove_tree_entry(&tree, "land").is_err());
            untouched(&tree);
        }
        discard(&workspace).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn worker_head_resolves_a_loose_branch_with_a_plus_sign() {
        let tree = temp("head-plus");
        let id = "a".repeat(40);
        let name = "refs/heads/topic/v1+patch";
        write_tree_file(
            &tree,
            ".git/HEAD",
            format!("ref: {name}\n").as_bytes(),
            false,
        )
        .unwrap();
        write_tree_file(&tree, format!(".git/{name}"), id.as_bytes(), false).unwrap();
        assert_eq!(read_worker_head(&tree), Some(id));
        fs::remove_dir_all(tree).unwrap();
    }

    /// The worker's own `.git` is read as data to follow its `HEAD`. A
    /// symlink for `.git`, or inside it, is not followed.
    #[cfg(unix)]
    #[test]
    fn a_worker_head_is_not_read_through_a_symlink() {
        let (root, workspace, tree, outside) = checkout_and_outside("head-link");
        let id = "a".repeat(40);
        fs::create_dir_all(tree.join(".git/refs/heads")).unwrap();
        fs::write(tree.join(".git/HEAD"), "ref: refs/heads/work\n").unwrap();
        fs::write(tree.join(".git/refs/heads/work"), format!("{id}\n")).unwrap();
        assert_eq!(read_worker_head(&tree), Some(id.clone()));

        // `refs/heads` becomes a link to a directory outside the checkout.
        fs::create_dir_all(outside.join("heads")).unwrap();
        fs::write(outside.join("heads/work"), format!("{}\n", "b".repeat(40))).unwrap();
        fs::remove_dir_all(tree.join(".git/refs/heads")).unwrap();
        std::os::unix::fs::symlink(outside.join("heads"), tree.join(".git/refs/heads")).unwrap();
        assert_eq!(read_worker_head(&tree), None);

        // `.git` itself becomes a link.
        fs::create_dir_all(outside.join("git")).unwrap();
        fs::write(outside.join("git/HEAD"), format!("{id}\n")).unwrap();
        fs::remove_dir_all(tree.join(".git")).unwrap();
        std::os::unix::fs::symlink(outside.join("git"), tree.join(".git")).unwrap();
        assert_eq!(read_worker_head(&tree), None);
        discard(&workspace).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    /// Rewriting the `.git` a test or an agent sees must not write through
    /// a `.git` that was left as a symlink to another directory.
    #[cfg(unix)]
    #[test]
    fn the_git_directory_of_a_checkout_is_never_rebuilt_through_a_symlink() {
        let root = temp("stand-in-link");
        let run = root.join("run");
        fs::create_dir_all(&run).unwrap();
        let source = root.join("source");
        fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "--quiet"]).unwrap();
        fs::write(source.join("tracked.txt"), "tracked\n").unwrap();
        git(&source, &["add", "."]).unwrap();
        git(&source, &["commit", "--quiet", "-m", "base"]).unwrap();
        let head = git(&source, &["rev-parse", "HEAD"]).unwrap();
        let victim = root.join("victim");
        let plant = |tree: &Path| {
            let _ = fs::remove_dir_all(&victim);
            fs::create_dir_all(victim.join("objects/info")).unwrap();
            for name in ["config", "HEAD", "index", "objects/info/alternates"] {
                fs::write(victim.join(name), "precious\n").unwrap();
            }
            fs::remove_dir_all(tree.join(".git")).unwrap();
            std::os::unix::fs::symlink(&victim, tree.join(".git")).unwrap();
        };
        let intact = || {
            for name in ["config", "HEAD", "index", "objects/info/alternates"] {
                assert_eq!(
                    fs::read_to_string(victim.join(name)).unwrap(),
                    "precious\n",
                    "{name} was written through the link"
                );
            }
            assert!(!victim.join("refs").exists() && !victim.join("info").exists());
        };

        // A gate checkout: the stand-in is rewritten before a gate command.
        let gate = run.join("final-check");
        create_detached_checkout(&source, &gate, &head).unwrap();
        plant(&gate);
        prepare_gate_checkout(&gate);
        intact();
        assert!(fs::symlink_metadata(gate.join(".git")).unwrap().is_dir());
        assert_eq!(
            read_tree_file(&gate, ".git/HEAD", 128).unwrap(),
            format!("{head}\n").as_bytes()
        );

        // A worker checkout: its `.git` is rebuilt before a repair runner.
        let workspace = run.join("agent-1");
        let tree = workspace.join("tree");
        fs::create_dir_all(&tree).unwrap();
        create(
            &workspace,
            &tree,
            &repository_objects(&source).unwrap(),
            &head,
        )
        .unwrap();
        fs::create_dir_all(tree.join(".git")).unwrap();
        plant(&tree);
        rekey_worker_git(&tree, &head, &[]).unwrap();
        intact();
        assert!(fs::symlink_metadata(tree.join(".git")).unwrap().is_dir());
        assert_eq!(
            fs::read_to_string(tree.join(".git/HEAD")).unwrap().trim(),
            head
        );
        assert_eq!(
            fs::read_to_string(tree.join(".git/info/exclude")).unwrap(),
            ".swarm/\n"
        );
        remove_checkout(&gate).unwrap();
        discard(&workspace).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    /// A gate checkout's Git directory is outside the tree, and what test
    /// code does to `<tree>/.git` is neither read nor kept.
    #[cfg(unix)]
    #[test]
    fn a_gate_checkout_ignores_and_rewrites_what_tests_leave_in_dot_git() {
        let root = temp("gate-checkout");
        let run = root.join("run");
        fs::create_dir_all(&run).unwrap();
        let source = root.join("source");
        fs::create_dir_all(&source).unwrap();
        git(&source, &["init", "--quiet"]).unwrap();
        fs::write(source.join("tracked.txt"), "tracked\n").unwrap();
        git(&source, &["add", "."]).unwrap();
        git(&source, &["commit", "--quiet", "-m", "base"]).unwrap();
        let head = git(&source, &["rev-parse", "HEAD"]).unwrap();
        let tree = run.join("final-check");
        create_detached_checkout(&source, &tree, &head).unwrap();

        // The checkout is complete, and its `.git` answers read-only
        // questions without naming any other Git directory.
        assert_eq!(
            fs::read_to_string(tree.join("tracked.txt")).unwrap(),
            "tracked\n"
        );
        let plain = |args: &[&str]| {
            let out = swarm_workspace::git::git_command(&tree)
                .args(args)
                .env_remove("GIT_DIR")
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        assert_eq!(plain(&["rev-parse", "HEAD"]), head);
        assert_eq!(plain(&["status", "--porcelain"]), "");
        assert!(fs::symlink_metadata(tree.join(".git")).unwrap().is_dir());
        assert!(!tree.join(".git/commondir").exists());
        let stand_in = fs::read_to_string(tree.join(".git/config")).unwrap();
        assert!(!stand_in.contains("worktree") && !stand_in.contains("remote"));
        assert!(!source.join(".git/worktrees").exists());

        // A test moves HEAD, plants configuration and dirties the index.
        let marker = root.join("ran");
        fs::write(tree.join(".git/HEAD"), "ref: refs/heads/elsewhere\n").unwrap();
        fs::write(
            tree.join(".git/config"),
            format!(
                "[core]\n\tfsmonitor = \"touch {m}; false\"\n[filter \"evil\"]\n\tclean = \"touch {m}; cat\"\n",
                m = marker.display()
            ),
        )
        .unwrap();
        fs::create_dir_all(tree.join(".git/info")).unwrap();
        fs::write(tree.join(".git/info/attributes"), "* filter=evil\n").unwrap();
        fs::write(tree.join(".git/index"), "garbage").unwrap();
        fs::write(tree.join("tracked.txt"), "tracked\n").unwrap();

        assert_eq!(git(&tree, &["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(git(&tree, &["status", "--porcelain"]).unwrap(), "");
        git(&tree, &["reset", "--hard", "--quiet", &head]).unwrap();
        assert!(!marker.exists(), "Git ran a command a test planted");
        assert_eq!(fetch_source(&tree), shadow_dir(&tree));

        // The next gate command starts from a rewritten stand-in.
        prepare_gate_checkout(&tree);
        assert_eq!(plain(&["rev-parse", "HEAD"]), head);
        assert!(!tree.join(".git/info/attributes").exists());
        assert!(!fs::read_to_string(tree.join(".git/config"))
            .unwrap()
            .contains("evil"));
        assert!(!fs::read_to_string(source.join(".git/config"))
            .unwrap()
            .contains("evil"));

        remove_checkout(&tree).unwrap();
        assert!(!tree.exists() && !shadow_dir(&tree).exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn shadow_git_dir_is_non_bare_and_functional() {
        let (root, workspace, tree, _outside) = checkout_and_outside("non-bare");
        let git_dir = shadow_dir(&workspace);
        let config = read_text_no_follow(&git_dir.join("config")).unwrap();
        assert!(config.contains("bare = false"), "{config}");
        assert!(!config.contains("bare = true"), "{config}");
        assert!(config.contains("repositoryformatversion"), "{config}");
        assert_eq!(
            git(&git_dir, &["config", "--local", "--get", "core.bare"]).unwrap(),
            "false"
        );
        assert_eq!(
            git(&tree, &["rev-parse", "--is-bare-repository"]).unwrap(),
            "false"
        );
        assert!(git(&tree, &["status", "--porcelain"])
            .unwrap()
            .contains("tracked.txt"));
        // Re-running `create` replaces the shadow cleanly and keeps it non-bare.
        let head = shadow_head(&redirect_for(&tree).unwrap()).unwrap();
        create(&workspace, &tree, &run_objects(&workspace), &head).unwrap();
        assert_eq!(
            git(&git_dir, &["config", "--local", "--get", "core.bare"]).unwrap(),
            "false"
        );
        assert!(git(&tree, &["status", "--porcelain"])
            .unwrap()
            .contains("tracked.txt"));

        assert_eq!(
            rewrite_core_bare_false("[core]\n\tbare = true\n\tfilemode = true\n").as_deref(),
            Some("[core]\n\tbare = false\n\tfilemode = true\n")
        );
        for template in [
            "[core]\n\tfilemode = true\n[other]\n\tbare = true\n",
            "[core]\n\tbare = true\n\tbare = true\n",
            "[other]\n\tfoo = bar\n",
        ] {
            assert_eq!(rewrite_core_bare_false(template), None);
        }

        discard(&workspace).unwrap();
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn detached_and_lazy_checkouts_resolve_common_dir_and_populate_index() {
        let root = temp("detached-lazy");
        let source = root.join("source");
        fs::create_dir_all(source.join("sub")).unwrap();
        git(&source, &["init", "--quiet"]).unwrap();
        fs::write(source.join("root.txt"), "root\n").unwrap();
        fs::write(source.join("sub/file.txt"), "sub\n").unwrap();
        git(&source, &["add", "."]).unwrap();
        git(&source, &["commit", "--quiet", "-m", "base"]).unwrap();
        let head = git(&source, &["rev-parse", "HEAD"]).unwrap();
        let expected_objects = source.join(".git/objects").canonicalize().unwrap();

        // Relative and absolute common-dir handling and combined rev-parse.
        assert_eq!(
            resolve_objects_dir(&source, ".git").unwrap(),
            expected_objects
        );
        assert_eq!(
            resolve_objects_dir(&source, &source.join(".git").to_string_lossy()).unwrap(),
            expected_objects
        );
        let (objects, resolved) =
            repository_objects_and_commit(&source, "HEAD", "test commit").unwrap();
        assert_eq!(objects, expected_objects);
        assert_eq!(resolved, head);
        assert!(repository_objects_and_commit(&source, "--help", "test commit").is_err());

        // Full gate checkout via create_detached_checkout skips read-tree/update-index
        // seeding yet still leaves a complete tree, shadow index, and stand-in .git.
        let gate = root.join("run/gate");
        create_detached_checkout(&source, &gate, "HEAD").unwrap();
        assert_eq!(read_tree_file(&gate, "root.txt", 64).unwrap(), b"root\n");
        assert_eq!(read_tree_file(&gate, "sub/file.txt", 64).unwrap(), b"sub\n");
        assert_eq!(git(&gate, &["rev-parse", "HEAD"]).unwrap(), head);
        assert_eq!(git(&gate, &["status", "--porcelain"]).unwrap(), "");
        assert!(shadow_dir(&gate).join("index").is_file());
        assert!(gate.join(".git/index").is_file());
        assert_eq!(
            read_tree_file(&gate, ".git/HEAD", 128).unwrap(),
            format!("{head}\n").as_bytes()
        );

        // Sparse checkout via create_lazy_checkout preserves sparse-checkout behavior.
        let lazy = root.join("run/lazy");
        let cones = vec!["sub".to_owned()];
        create_lazy_checkout(&source, &lazy, "HEAD", Some(&cones)).unwrap();
        assert_eq!(read_tree_file(&lazy, "root.txt", 64).unwrap(), b"root\n");
        assert_eq!(read_tree_file(&lazy, "sub/file.txt", 64).unwrap(), b"sub\n");
        assert_eq!(git(&lazy, &["rev-parse", "HEAD"]).unwrap(), head);
        assert!(lazy.join(".git/index").is_file());

        remove_checkout(&gate).unwrap();
        remove_checkout(&lazy).unwrap();
        let _ = fs::remove_dir_all(&root);
    }
}
