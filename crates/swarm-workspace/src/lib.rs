//! File snapshots backed by a recursive copy, an APFS clone or a Linux overlay.

/// A runner group id is stored as a process id in the run registry.
pub fn runner_group_alive(pid: u32) -> bool {
    i32::try_from(pid).is_ok_and(|pgid| pgid > 0 && group_running(pgid))
}

mod atomic;
pub use atomic::write_atomic;
mod checkpoint;
pub mod disk;
pub mod git;
pub mod lazy;
pub mod nofollow;
#[cfg(target_os = "macos")]
pub mod proc_table;
mod rebase;
pub mod slot;
pub mod times;

pub use checkpoint::CheckpointStore;
pub use disk::{
    dir_disk_usage, dir_exclusive_bytes, dir_size_bytes, evict_to_floor, parse_df_pk_output,
    volume_free_bytes, volume_space, volume_total_bytes, DiskBudget, DiskUsageBreakdown,
    EvictionReport, VolumeSpace,
};
pub use rebase::{rebase_cargo_paths, RebaseStats};
pub use slot::{
    clear_slot_owner, group_running, record_slot_owner, slot_dir_of_tree, PoolStatus, SlotKind,
    SlotLease, SlotMeta, SlotPool, SlotStatus,
};
pub use times::{read_file_times, set_file_times, SavedTimes};

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strategy {
    Copy,
    Apfs,
    Overlay,
    Lazy,
}

#[derive(Debug, Clone)]
pub struct Workspace {
    pub agent: String,
    pub base: PathBuf,
    /// Where the agent reads and writes files.
    pub path: PathBuf,
    /// Holds overlay writes, or points to the whole tree for copies and clones.
    pub upper: PathBuf,
    pub strategy: Strategy,
}

pub struct WorkspaceManager {
    root: PathBuf,
}

impl WorkspaceManager {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The mount arguments an overlay workspace uses; exposed for dry runs.
    pub fn overlay_mount_args(&self, agent: &str, base: &Path) -> Vec<String> {
        let d = self.root.join(agent);
        vec![
            "-t".into(),
            "overlay".into(),
            "overlay".into(),
            "-o".into(),
            format!(
                "lowerdir={},upperdir={},workdir={}",
                base.display(),
                d.join("upper").display(),
                d.join("work").display()
            ),
            d.join("merged").display().to_string(),
        ]
    }

    pub fn create(&self, agent: &str, base: &Path, strategy: Strategy) -> io::Result<Workspace> {
        validate_agent(agent)?;
        let base = base.canonicalize()?;
        require_directory(&base)?;

        let root = absolute_root(&self.root)?;
        let d = root.join(agent);
        if inside_snapshot(&d, &base)? {
            return Err(invalid(
                "workspace directory must be outside the base snapshot",
            ));
        }
        let manager = Self::new(root);
        match strategy {
            Strategy::Overlay => manager.check_overlay(&base)?,
            Strategy::Apfs if !cfg!(target_os = "macos") => {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "APFS clones require macOS",
                ));
            }
            _ => {}
        }
        fs::create_dir_all(&manager.root)?;
        // Only the creator of this directory may clean up a failed attempt.
        fs::create_dir(&d)?;
        let ws = workspace(agent, &d, &base, strategy);
        let result = match strategy {
            Strategy::Copy | Strategy::Apfs => {
                copy_tree(&base, &ws.path, strategy).and_then(|()| {
                    if strategy == Strategy::Apfs {
                        File::create(d.join("apfs"))?;
                    }
                    Ok(())
                })
            }
            Strategy::Overlay => manager.mount(&ws, &d),
            Strategy::Lazy => match lazy::create_lazy_workspace(&manager.root, &d, &base) {
                Ok(true) => {
                    return Ok(Workspace {
                        path: d.join("merged"),
                        upper: d.join("upper"),
                        ..ws
                    });
                }
                Ok(false) => return Ok(ws),
                Err(error) => Err(error),
            },
        };
        if let Err(error) = result {
            let cleanup = if strategy == Strategy::Overlay && ws.path.is_dir() {
                unmount(&ws.path).and_then(|()| fs::remove_dir_all(&d))
            } else if strategy == Strategy::Lazy {
                // An interrupted mount may not have written its marker. An
                // empty-directory removal cannot descend into a live mount.
                lazy::unmount_lazy_fuse(&d).and_then(|()| {
                    match fs::remove_dir(d.join("merged")) {
                        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                        _ => {}
                    }
                    fs::remove_dir_all(&d)
                })
            } else {
                fs::remove_dir_all(&d)
            };
            if let Err(cleanup) = cleanup {
                return Err(io::Error::other(format!(
                    "{error}; cleanup of {} failed: {cleanup}",
                    d.display()
                )));
            }
            return Err(error);
        }
        Ok(ws)
    }

    pub fn open(&self, agent: &str, base: &Path) -> io::Result<Workspace> {
        let (d, strategy) = self.layout(agent)?;
        let mut ws = workspace(agent, &d, base, strategy);
        if strategy == Strategy::Lazy && lazy::lazy_overlay_kind(&d)?.is_some() {
            ws.path = d.join("merged");
            ws.upper = d.join("upper");
            if !mounted(&ws.path)? {
                return Err(io::Error::other("lazy overlay workspace is unmounted"));
            }
        } else if strategy == Strategy::Overlay && !mounted(&ws.path)? {
            return Err(io::Error::other("overlay workspace is unmounted"));
        }
        Ok(ws)
    }

    /// Names of the workspaces under the root, sorted. A missing root has none.
    pub fn list(&self) -> io::Result<Vec<String>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut names = BTreeSet::new();
        for entry in entries {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // A workspace destroyed while listing simply drops out.
            let is_dir = |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
            let d = entry.path();
            // A workspace holds either a copied or cloned tree, or an overlay mount.
            if validate_agent(&name).is_ok()
                && is_dir(&d)
                && (is_dir(&d.join("tree")) || is_dir(&d.join("merged")))
            {
                names.insert(name);
            }
        }
        Ok(names.into_iter().collect())
    }

    pub fn destroy(&self, ws: &Workspace) -> io::Result<()> {
        self.destroy_agent(&ws.agent)
    }

    pub fn destroy_agent(&self, agent: &str) -> io::Result<()> {
        let (d, strategy) = self.layout(agent)?;
        if strategy == Strategy::Overlay {
            unmount(&d.join("merged"))?;
        } else if strategy == Strategy::Lazy && lazy::lazy_overlay_kind(&d)?.is_some() {
            lazy::unmount_lazy_fuse(&d)?;
        }
        fs::remove_dir_all(d)
    }

    fn layout(&self, agent: &str) -> io::Result<(PathBuf, Strategy)> {
        validate_agent(agent)?;
        let d = self.root.canonicalize()?.join(agent);
        require_directory(&d)?;
        let strategy = if lazy::lazy_overlay_kind(&d)?.is_some() {
            require_directory(&d.join("merged"))?;
            Strategy::Lazy
        } else if fs::symlink_metadata(d.join("merged")).is_ok() {
            require_directory(&d.join("merged"))?;
            Strategy::Overlay
        } else {
            require_directory(&d.join("tree"))?;
            if d.join("lazy").is_file() {
                Strategy::Lazy
            } else if d.join("apfs").is_file() {
                Strategy::Apfs
            } else {
                Strategy::Copy
            }
        };
        Ok((d, strategy))
    }

    pub(crate) fn check_overlay(&self, base: &Path) -> io::Result<()> {
        if !cfg!(target_os = "linux") {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "overlayfs requires Linux",
            ));
        }
        validate_overlay_paths(&[&self.root, base], base)
    }

    fn mount(&self, ws: &Workspace, d: &Path) -> io::Result<()> {
        for sub in ["upper", "work", "merged"] {
            fs::create_dir(d.join(sub))?;
        }
        if !Command::new("mount")
            .args(self.overlay_mount_args(&ws.agent, &ws.base))
            .status()?
            .success()
        {
            return Err(io::Error::other(
                "overlay mount failed; check filesystem support and privileges",
            ));
        }
        Ok(())
    }
}

fn workspace(agent: &str, dir: &Path, base: &Path, strategy: Strategy) -> Workspace {
    let (path, upper) = match strategy {
        Strategy::Copy | Strategy::Apfs | Strategy::Lazy => (dir.join("tree"), dir.join("tree")),
        Strategy::Overlay => (dir.join("merged"), dir.join("upper")),
    };
    Workspace {
        agent: agent.to_owned(),
        base: base.to_owned(),
        path,
        upper,
        strategy,
    }
}

/// Repo-relative file and symlink changes, including deletions. Build and Git
/// metadata are excluded. For overlay workspaces (or whenever an overlay upper
/// directory exists), inspects `ws.upper` directly in O(|upper|) time rather
/// than scanning and byte-comparing the entire repository tree.
pub fn changed_files(ws: &Workspace) -> io::Result<Vec<PathBuf>> {
    if ws.strategy == Strategy::Overlay || (ws.upper != ws.path && ws.upper.is_dir()) {
        return changed_files_overlay(ws);
    }
    if ws.strategy == Strategy::Lazy {
        if let Some(ws_dir) = ws.path.parent() {
            if ws_dir.join("lazy").is_file() {
                return lazy::changed_files_lazy(ws_dir, &ws.path);
            }
        }
    }
    let mut base = BTreeSet::new();
    let mut tree = BTreeSet::new();
    collect_files(&ws.base, Path::new(""), &mut base)?;
    collect_files(&ws.path, Path::new(""), &mut tree)?;
    let mut out = Vec::new();
    for path in base.union(&tree) {
        if !base.contains(path)
            || !tree.contains(path)
            || !same_file(&ws.base.join(path), &ws.path.join(path))?
        {
            out.push(path.clone());
        }
    }
    Ok(out)
}

fn changed_files_overlay(ws: &Workspace) -> io::Result<Vec<PathBuf>> {
    let mut changed = BTreeSet::new();
    walk_overlay_upper(&ws.base, &ws.upper, Path::new(""), &mut changed)?;
    Ok(changed.into_iter().collect())
}

fn walk_overlay_upper(
    base: &Path,
    upper: &Path,
    relative: &Path,
    changed: &mut BTreeSet<PathBuf>,
) -> io::Result<()> {
    let dir_path = upper.join(relative);
    let mut entries = Vec::new();
    let mut is_opaque = is_overlay_opaque_xattr(&dir_path);

    for entry in fs::read_dir(&dir_path)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".wh..wh..opq" {
            is_opaque = true;
            continue;
        }
        entries.push((name, entry.path()));
    }

    if is_opaque && fs::symlink_metadata(base.join(relative)).is_ok_and(|m| m.is_dir()) {
        let mut base_files = BTreeSet::new();
        collect_files(base, relative, &mut base_files)?;
        for bf in base_files {
            if fs::symlink_metadata(upper.join(&bf))
                .err()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                changed.insert(bf);
            }
        }
    }

    for (name, upper_entry_path) in entries {
        if name == ".git" || (relative.as_os_str().is_empty() && name == "target") {
            continue;
        }

        if let Some(target_name) = strip_wh_prefix(&name) {
            if target_name.is_empty()
                || target_name == ".git"
                || (relative.as_os_str().is_empty() && target_name == "target")
            {
                continue;
            }
            let target_rel = relative.join(target_name);
            record_whiteout(base, &target_rel, changed)?;
            continue;
        }

        let meta = fs::symlink_metadata(&upper_entry_path)?;
        let rel = relative.join(&name);

        if is_char_whiteout(&meta) {
            record_whiteout(base, &rel, changed)?;
            continue;
        }

        if meta.is_dir() {
            if fs::symlink_metadata(base.join(&rel)).is_ok_and(|bm| !bm.is_dir()) {
                changed.insert(rel.clone());
            }
            walk_overlay_upper(base, upper, &rel, changed)?;
        } else if meta.is_file() || meta.is_symlink() {
            match fs::symlink_metadata(base.join(&rel)) {
                Err(e) if overlay_base_entry_missing(&e) => {
                    changed.insert(rel);
                }
                Ok(bm) if bm.is_dir() => {
                    collect_files(base, &rel, changed)?;
                    changed.insert(rel);
                }
                Ok(_) => {
                    if !same_file(&base.join(&rel), &upper_entry_path)? {
                        changed.insert(rel);
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    Ok(())
}

fn overlay_base_entry_missing(error: &io::Error) -> bool {
    // An upper directory can replace a base file, so its children have no base entries.
    matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    )
}

fn record_whiteout(
    base: &Path,
    target_rel: &Path,
    changed: &mut BTreeSet<PathBuf>,
) -> io::Result<()> {
    match fs::symlink_metadata(base.join(target_rel)) {
        Ok(m) if m.is_dir() => collect_files(base, target_rel, changed),
        Ok(_) => {
            changed.insert(target_rel.to_path_buf());
            Ok(())
        }
        Err(e) if overlay_base_entry_missing(&e) => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(unix)]
fn strip_wh_prefix(name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    use std::os::unix::ffi::{OsStrExt, OsStringExt};
    let bytes = name.as_bytes();
    bytes
        .strip_prefix(b".wh.")
        .map(|rest| std::ffi::OsString::from_vec(rest.to_vec()))
}

#[cfg(not(unix))]
fn strip_wh_prefix(name: &std::ffi::OsStr) -> Option<std::ffi::OsString> {
    name.to_str()
        .and_then(|s| s.strip_prefix(".wh."))
        .map(std::ffi::OsString::from)
}

#[cfg(unix)]
fn is_char_whiteout(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    meta.file_type().is_char_device() && meta.rdev() == 0
}

#[cfg(not(unix))]
fn is_char_whiteout(_meta: &fs::Metadata) -> bool {
    false
}

#[cfg(target_os = "linux")]
fn is_overlay_opaque_xattr(path: &Path) -> bool {
    use std::ffi::{c_char, c_void, CString};
    use std::os::unix::ffi::OsStrExt;

    extern "C" {
        fn lgetxattr(
            path: *const c_char,
            name: *const c_char,
            value: *mut c_void,
            size: usize,
        ) -> isize;
    }

    let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    for attr in [
        b"trusted.overlay.opaque\0".as_slice(),
        b"user.overlay.opaque\0",
    ] {
        let mut buf = [0u8; 4];
        // Both path and attr are NUL-terminated; buf is valid for 4 bytes.
        let n = unsafe {
            lgetxattr(
                c_path.as_ptr(),
                attr.as_ptr().cast::<c_char>(),
                buf.as_mut_ptr().cast::<c_void>(),
                buf.len(),
            )
        };
        if n == 1 && buf[0] == b'y' {
            return true;
        }
    }
    false
}

#[cfg(not(target_os = "linux"))]
fn is_overlay_opaque_xattr(_path: &Path) -> bool {
    false
}

fn same_file(a: &Path, b: &Path) -> io::Result<bool> {
    let left = fs::symlink_metadata(a)?;
    let right = fs::symlink_metadata(b)?;
    if left.file_type() != right.file_type() {
        return Ok(false);
    }
    if left.is_symlink() {
        // Path equality ignores trailing slashes, which can change link resolution.
        return Ok(fs::read_link(a)?.as_os_str() == fs::read_link(b)?.as_os_str());
    }
    if !left.is_file() || left.len() != right.len() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if (left.permissions().mode() ^ right.permissions().mode()) & 0o111 != 0 {
            return Ok(false);
        }
    }
    let len = left.len();
    let (mut ra, mut rb) = (NamedReader::open(a)?, NamedReader::open(b)?);
    same_contents(&mut ra, &mut rb, len)
}

/// Compares the first `len` bytes of two readers. A reader that ends early
/// means its file shrank after the size was read, so the files differ.
fn same_contents<A: Read, B: Read>(a: &mut A, b: &mut B, len: u64) -> io::Result<bool> {
    let mut remaining = len;
    let (mut left_buf, mut right_buf) = ([0; 16384], [0; 16384]);
    while remaining > 0 {
        let size = remaining.min(left_buf.len() as u64) as usize;
        if !fill(a, &mut left_buf[..size])? || !fill(b, &mut right_buf[..size])? {
            return Ok(false);
        }
        if left_buf[..size] != right_buf[..size] {
            return Ok(false);
        }
        remaining -= size as u64;
    }
    Ok(true)
}

/// `read_exact`, except that end of file is `Ok(false)` rather than an error.
fn fill<R: Read>(reader: &mut R, buf: &mut [u8]) -> io::Result<bool> {
    match reader.read_exact(buf) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(e) => Err(e),
    }
}

/// A file opened for comparison whose I/O errors name the file.
struct NamedReader<'a> {
    path: &'a Path,
    file: File,
}

impl<'a> NamedReader<'a> {
    fn open(path: &'a Path) -> io::Result<Self> {
        let file = File::open(path).map_err(|e| named_io_error(path, e))?;
        Ok(Self { path, file })
    }
}

impl Read for NamedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file
            .read(buf)
            .map_err(|e| named_io_error(self.path, e))
    }
}

fn named_io_error(path: &Path, err: io::Error) -> io::Error {
    io::Error::new(err.kind(), format!("{}: {err}", path.display()))
}

fn validate_agent(agent: &str) -> io::Result<()> {
    if !agent.is_empty()
        && agent
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        Ok(())
    } else {
        Err(invalid("agent id must be [A-Za-z0-9_-]+"))
    }
}

// Resolve existing ancestors before checking containment, even when root has
// missing components. Path components are handled by the filesystem where possible.
fn absolute_root(path: &Path) -> io::Result<PathBuf> {
    let path = std::path::absolute(path)?;
    match path.canonicalize() {
        Ok(path) => Ok(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or(e)?;
            let parent = absolute_root(parent)?;
            if let Some(name) = path.file_name() {
                Ok(parent.join(name))
            } else if path.ends_with("..") {
                Ok(parent.parent().unwrap_or(&parent).to_owned())
            } else {
                Err(invalid("invalid workspace root"))
            }
        }
        Err(e) => Err(e),
    }
}

pub(crate) fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn inside_snapshot(path: &Path, base: &Path) -> io::Result<bool> {
    if path.starts_with(base) {
        return Ok(true);
    }
    // Case-insensitive filesystems can spell the same ancestor differently.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let base = fs::metadata(base)?;
        for ancestor in path.ancestors() {
            match fs::metadata(ancestor) {
                Ok(m) if m.dev() == base.dev() && m.ino() == base.ino() => return Ok(true),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(false)
}

pub(crate) fn require_directory(path: &Path) -> io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("not a directory: {}", path.display()),
        ))
    }
}

fn mounted(path: &Path) -> io::Result<bool> {
    match Command::new("mountpoint")
        .arg("--quiet")
        .arg("--")
        .arg(path)
        .status()?
        .code()
    {
        Some(0) => Ok(true),
        Some(32) => Ok(false),
        _ => Err(io::Error::other(format!(
            "could not inspect mount: {}",
            path.display()
        ))),
    }
}

pub(crate) fn validate_overlay_paths(paths: &[&Path], base: &Path) -> io::Result<()> {
    for path in paths {
        let value = path
            .to_str()
            .ok_or_else(|| invalid("overlay paths must be UTF-8"))?;
        if value.contains([',', ':', '\\', '"', '\n']) {
            return Err(invalid(
                "overlay paths cannot contain commas, colons, backslashes, quotes or newlines",
            ));
        }
    }
    match fs::symlink_metadata(base.join(".git")) {
        Ok(_) => Err(invalid(
            "overlay bases must be Git-free snapshots (for example, from git archive)",
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn unmount(path: &Path) -> io::Result<()> {
    if mounted(path)? {
        if !Command::new("umount").arg(path).status()?.success() {
            return Err(io::Error::other(
                "could not unmount overlay; workspace retained",
            ));
        }
        if mounted(path)? {
            return Err(io::Error::other(
                "umount exited successfully but overlay is still mounted; workspace retained",
            ));
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path, strategy: Strategy) -> io::Result<()> {
    if strategy == Strategy::Apfs {
        return clone_tree_apfs(from, to, true, false);
    }
    copy_tree_recursive(from, to, strategy, true, false)
}

/// Clones or copies the entire `from` directory tree (including `target/` and `.git`)
/// into `to`, preserving file mtimes across both APFS clones and recursive copy fallbacks.
pub(crate) fn clone_tree_full(from: &Path, to: &Path, strategy: Strategy) -> io::Result<()> {
    if strategy == Strategy::Apfs {
        return clone_tree_apfs(from, to, false, true);
    }
    copy_tree_recursive(from, to, Strategy::Copy, false, true)
}

fn remove_if_empty_dir(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            if fs::read_dir(path)?.next().is_none() {
                fs::remove_dir(path)?;
            }
            Ok(())
        }
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn ensure_dir_handle(to: &Path) -> io::Result<nofollow::DirHandle> {
    if let Some(parent) = to.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Some(name) = to.file_name() {
            if let Ok(parent_h) = nofollow::DirHandle::open(parent) {
                return parent_h.create_dir_at(name);
            }
        }
    }
    nofollow::create_private_dir(to)?;
    nofollow::DirHandle::open(to)
}

fn clone_tree_apfs(from: &Path, to: &Path, skip_git: bool, preserve_times: bool) -> io::Result<()> {
    remove_if_empty_dir(to)?;

    if skip_git && fs::symlink_metadata(from.join(".git")).is_ok() {
        // Skip top-level `.git`, using O(1) directory `clonefile` for each remaining entry.
        if nofollow::DIR_HANDLES {
            let src_dir = nofollow::DirHandle::open(from)?;
            let dst_dir = ensure_dir_handle(to)?;
            for name in src_dir.list_names()? {
                if name == ".git" {
                    continue;
                }
                match src_dir.entry_kind_at(&name)? {
                    nofollow::EntryKind::Dir => {
                        let src = from.join(&name);
                        let dst = to.join(&name);
                        clone_tree_apfs(&src, &dst, true, preserve_times)?;
                    }
                    nofollow::EntryKind::Symlink => {
                        let target = src_dir.read_link_at(&name)?;
                        let _ = dst_dir.remove_at(&name);
                        dst_dir.symlink_at(&target, &name)?;
                    }
                    nofollow::EntryKind::File => {
                        let src = from.join(&name);
                        let dst = to.join(&name);
                        clone_file_with_fallback_at(
                            &src_dir,
                            &dst_dir,
                            &name,
                            &src,
                            &dst,
                            preserve_times,
                        )?;
                    }
                    nofollow::EntryKind::Other => {
                        return Err(invalid("snapshot contains a special file"));
                    }
                }
            }
            return Ok(());
        }
        ensure_dir(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let src = entry.path();
            let dst = to.join(name);
            let kind = entry.file_type()?;
            if kind.is_dir() {
                clone_tree_apfs(&src, &dst, true, preserve_times)?;
            } else if kind.is_symlink() {
                copy_link(&src, &dst)?;
            } else if kind.is_file() {
                clone_file_with_fallback(&src, &dst, preserve_times)?;
            } else {
                return Err(invalid("snapshot contains a special file"));
            }
        }
        return Ok(());
    }

    match clonefile_raw(from, to) {
        Ok(()) => Ok(()),
        Err(err) if is_clonefile_fallback(&err) => {
            copy_tree_recursive(from, to, Strategy::Apfs, skip_git, preserve_times)
        }
        Err(err) => Err(io::Error::other(format!(
            "could not clone {}: {err}",
            from.display()
        ))),
    }
}

fn ensure_dir(to: &Path) -> io::Result<()> {
    match fs::create_dir(to) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && nofollow::real_dir(to) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(io::Error::other(format!(
            "{} is not a directory",
            to.display()
        ))),
        Err(e) => Err(e),
    }
}

fn copy_tree_recursive(
    from: &Path,
    to: &Path,
    strategy: Strategy,
    skip_git: bool,
    preserve_times: bool,
) -> io::Result<()> {
    if nofollow::DIR_HANDLES {
        let src_dir = nofollow::DirHandle::open(from)?;
        let dst_dir = ensure_dir_handle(to)?;
        return copy_tree_handles(&src_dir, &dst_dir, strategy, skip_git, preserve_times);
    }
    ensure_dir(to)?;
    for entry in fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        if skip_git && name == ".git" {
            continue;
        }
        let src = entry.path();
        let dest = to.join(name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree_recursive(&src, &dest, strategy, skip_git, preserve_times)?;
        } else if kind.is_symlink() {
            copy_link(&src, &dest)?;
        } else if kind.is_file() {
            if strategy == Strategy::Apfs {
                clone_file_with_fallback(&src, &dest, preserve_times)?;
            } else {
                copy_file_maybe_times(&src, &dest, preserve_times)?;
            }
        } else if skip_git {
            return Err(invalid("snapshot contains a special file"));
        }
    }
    Ok(())
}

fn copy_tree_handles(
    src_dir: &nofollow::DirHandle,
    dst_dir: &nofollow::DirHandle,
    strategy: Strategy,
    skip_git: bool,
    preserve_times: bool,
) -> io::Result<()> {
    for name in src_dir.list_names()? {
        if skip_git && name == ".git" {
            continue;
        }
        match src_dir.entry_kind_at(&name)? {
            nofollow::EntryKind::Dir => {
                let src_child = src_dir.open_dir_at(&name)?;
                let dst_child = dst_dir.create_dir_at(&name)?;
                copy_tree_handles(&src_child, &dst_child, strategy, skip_git, preserve_times)?;
            }
            nofollow::EntryKind::Symlink => {
                let target = src_dir.read_link_at(&name)?;
                let _ = dst_dir.remove_at(&name);
                dst_dir.symlink_at(&target, &name)?;
            }
            nofollow::EntryKind::File => {
                if strategy == Strategy::Apfs {
                    let src = src_dir.opened_at().join(&name);
                    let dst = dst_dir.opened_at().join(&name);
                    clone_file_with_fallback_at(
                        src_dir,
                        dst_dir,
                        &name,
                        &src,
                        &dst,
                        preserve_times,
                    )?;
                } else {
                    copy_file_handles(src_dir, dst_dir, &name, preserve_times)?;
                }
            }
            nofollow::EntryKind::Other => {
                if skip_git {
                    return Err(invalid("snapshot contains a special file"));
                }
            }
        }
    }
    Ok(())
}

fn copy_file_handles(
    src_dir: &nofollow::DirHandle,
    dst_dir: &nofollow::DirHandle,
    name: &std::ffi::OsStr,
    preserve_times: bool,
) -> io::Result<()> {
    let mut src_file = src_dir.open_file_at(name)?;
    let meta = src_file.metadata()?;
    let saved_times = if preserve_times {
        Some(times::read_file_times(&meta))
    } else {
        None
    };
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o777
    };
    #[cfg(not(unix))]
    let mode = 0o644;
    let _ = dst_dir.remove_at(name);
    let mut dst_file = dst_dir.create_new_mode_at(name, mode)?;
    io::copy(&mut src_file, &mut dst_file)?;
    drop(dst_file);
    if let Some(times) = saved_times {
        times::set_file_times_at(dst_dir, name, times)?;
    }
    Ok(())
}

fn clone_file_with_fallback_at(
    src_dir: &nofollow::DirHandle,
    dst_dir: &nofollow::DirHandle,
    name: &std::ffi::OsStr,
    from: &Path,
    to: &Path,
    preserve_times: bool,
) -> io::Result<()> {
    match clonefile_raw(from, to) {
        Ok(()) => Ok(()),
        Err(err) if is_clonefile_fallback(&err) => {
            copy_file_handles(src_dir, dst_dir, name, preserve_times)
        }
        Err(err) => Err(io::Error::other(format!(
            "could not clone {}: {err}",
            from.display()
        ))),
    }
}

fn copy_file_maybe_times(from: &Path, to: &Path, preserve_times: bool) -> io::Result<()> {
    let mut src_file = nofollow::open_regular_no_follow(from)?;
    let meta = src_file.metadata()?;
    let saved_times = if preserve_times {
        Some(times::read_file_times(&meta))
    } else {
        None
    };
    let mut dst_file = nofollow::create_no_follow(to)?;
    io::copy(&mut src_file, &mut dst_file)?;
    drop(dst_file);
    if let Some(times) = saved_times {
        times::set_file_times(to, times)?;
    }
    Ok(())
}

fn clone_file_with_fallback(from: &Path, to: &Path, preserve_times: bool) -> io::Result<()> {
    match clonefile_raw(from, to) {
        Ok(()) => Ok(()),
        Err(err) if is_clonefile_fallback(&err) => copy_file_maybe_times(from, to, preserve_times),
        Err(err) => Err(io::Error::other(format!(
            "could not clone {}: {err}",
            from.display()
        ))),
    }
}

fn is_clonefile_fallback(err: &io::Error) -> bool {
    #[cfg(target_os = "macos")]
    {
        const EEXIST: i32 = 17;
        const EXDEV: i32 = 18;
        const EINVAL: i32 = 22;
        const ENOTSUP: i32 = 45;
        const EOPNOTSUPP: i32 = 102;
        if matches!(
            err.raw_os_error(),
            Some(EEXIST | EXDEV | EINVAL | ENOTSUP | EOPNOTSUPP)
        ) {
            return true;
        }
    }
    matches!(
        err.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::AlreadyExists
    )
}

#[cfg(unix)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(from)?, to)
}

#[cfg(windows)]
fn copy_link(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file, FileTypeExt};
    let target = fs::read_link(from)?;
    if fs::symlink_metadata(from)?.file_type().is_symlink_dir() {
        symlink_dir(target, to)
    } else {
        symlink_file(target, to)
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn clonefile_raw(from: &Path, to: &Path) -> io::Result<()> {
    use std::ffi::{c_char, c_int, CString};
    use std::os::unix::ffi::OsStrExt;

    extern "C" {
        fn clonefile(src: *const c_char, dst: *const c_char, flags: c_int) -> c_int;
    }
    let src = CString::new(from.as_os_str().as_bytes())?;
    let dst = CString::new(to.as_os_str().as_bytes())?;
    // Both pointers refer to live NUL-terminated paths. The destination must not exist.
    if unsafe { clonefile(src.as_ptr(), dst.as_ptr(), 0) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn clonefile_raw(_: &Path, _: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "APFS clones require macOS",
    ))
}

fn collect_files(root: &Path, relative: &Path, files: &mut BTreeSet<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(root.join(relative))? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" || (relative.as_os_str().is_empty() && name == "target") {
            continue;
        }
        let path = relative.join(name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            collect_files(root, &path, files)?;
        } else if kind.is_file() || kind.is_symlink() {
            files.insert(path);
        }
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("swarm-ws-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn copy_workspace_tracks_changes() {
        let base = tmp("base");
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(base.join("src/a.rs"), "a").unwrap();
        fs::write(base.join("README"), "r").unwrap();

        let mgr = WorkspaceManager::new(tmp("root"));
        let ws = mgr.create("agent-1", &base, Strategy::Copy).unwrap();
        assert!(changed_files(&ws).unwrap().is_empty());

        fs::write(ws.path.join("src/a.rs"), "changed").unwrap();
        fs::write(ws.path.join("src/new.rs"), "new").unwrap();
        assert_eq!(
            changed_files(&ws).unwrap(),
            vec![PathBuf::from("src/a.rs"), PathBuf::from("src/new.rs")]
        );
        // The base is untouched.
        assert_eq!(fs::read_to_string(base.join("src/a.rs")).unwrap(), "a");

        assert!(mgr.create("agent-1", &base, Strategy::Copy).is_err());
        mgr.destroy(&ws).unwrap();
        assert!(!ws.path.exists());
    }

    #[cfg(unix)]
    #[test]
    fn changed_files_reports_removing_a_symlink_target_trailing_slash() {
        use std::os::unix::fs::symlink;

        let root = tmp("link-trailing-slash");
        for strategy in [Strategy::Copy, Strategy::Apfs, Strategy::Overlay] {
            let ws = workspace("agent", &root, &root.join("base"), strategy);
            for dir in [&ws.base, &ws.upper] {
                fs::create_dir_all(dir).unwrap();
                fs::write(dir.join("config"), "enabled").unwrap();
                symlink("config", dir.join("unchanged")).unwrap();
            }
            symlink("config/", ws.base.join("current")).unwrap();
            symlink("config", ws.upper.join("current")).unwrap();

            assert_eq!(changed_files(&ws).unwrap(), vec![PathBuf::from("current")]);
            fs::remove_dir_all(&root).unwrap();
        }
    }

    /// A reader whose every read fails with a real error.
    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "read refused",
            ))
        }
    }

    #[test]
    fn same_contents_treats_a_reader_ending_early_as_different() {
        // The recorded length is 10, but the first file was truncated to 3 bytes.
        let mut short: &[u8] = b"abc";
        let mut full: &[u8] = b"abcdefghij";
        assert!(!same_contents(&mut short, &mut full, 10).unwrap());
        let mut full: &[u8] = b"abcdefghij";
        let mut short: &[u8] = b"abc";
        assert!(!same_contents(&mut full, &mut short, 10).unwrap());
        let mut same: &[u8] = b"abcdefghij";
        let mut equal: &[u8] = b"abcdefghij";
        assert!(same_contents(&mut same, &mut equal, 10).unwrap());
    }

    #[test]
    fn same_contents_propagates_read_errors() {
        let mut full: &[u8] = b"abcdefghij";
        let err = same_contents(&mut FailingReader, &mut full, 10).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        let mut full: &[u8] = b"abcdefghij";
        let err = same_contents(&mut full, &mut FailingReader, 10).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn rejects_path_like_agent_ids() {
        let mgr = WorkspaceManager::new(tmp("root2"));
        assert!(mgr
            .create("../escape", Path::new("."), Strategy::Copy)
            .is_err());
    }

    #[test]
    fn overlay_args_point_at_agent_dirs() {
        let mgr = WorkspaceManager::new("/ws");
        let args = mgr.overlay_mount_args("a1", Path::new("/snap/abc"));
        assert_eq!(
            args[4],
            "lowerdir=/snap/abc,upperdir=/ws/a1/upper,workdir=/ws/a1/work"
        );
        assert_eq!(args[5], "/ws/a1/merged");
    }

    #[test]
    fn overlay_reports_file_replaced_by_populated_directory() {
        let root = tmp("overlay-file-to-dir");
        let ws = workspace("agent", &root, &root.join("base"), Strategy::Overlay);
        fs::create_dir_all(&ws.base).unwrap();
        fs::write(ws.base.join("config"), "old").unwrap();
        fs::create_dir_all(ws.upper.join("config/nested")).unwrap();
        fs::write(ws.upper.join("config/default.toml"), "new").unwrap();
        fs::write(ws.upper.join("config/nested/local.toml"), "local").unwrap();
        fs::write(ws.upper.join("config/.wh.absent"), "").unwrap();

        assert_eq!(
            changed_files(&ws).unwrap(),
            vec![
                PathBuf::from("config"),
                PathBuf::from("config/default.toml"),
                PathBuf::from("config/nested/local.toml"),
            ]
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn overlay_changed_files_fast_path_tracks_add_modify_delete_and_ignores_meta() {
        let root = tmp("overlay-fast");
        let base = root.join("base");
        let upper = root.join("upper");
        // Intentionally leave `merged` non-existent to prove the fast-path inspects
        // `ws.upper` directly rather than walking `ws.path`.
        let merged = root.join("merged-unused");

        fs::create_dir_all(base.join("src")).unwrap();
        fs::create_dir_all(base.join("removed_dir/sub")).unwrap();
        fs::create_dir_all(base.join("opaque_dir")).unwrap();
        fs::create_dir_all(base.join("crates/a/target")).unwrap();
        fs::write(base.join("src/unchanged.rs"), "same").unwrap();
        fs::write(base.join("src/copied_up_same.rs"), "identical").unwrap();
        fs::write(base.join("src/modified.rs"), "old").unwrap();
        fs::write(base.join("src/deleted.rs"), "bye").unwrap();
        fs::write(base.join("removed_dir/a.rs"), "ra").unwrap();
        fs::write(base.join("removed_dir/sub/b.rs"), "rb").unwrap();
        fs::write(base.join("opaque_dir/old_gone.rs"), "gone").unwrap();
        fs::write(base.join("opaque_dir/kept_same.rs"), "kept").unwrap();
        fs::write(base.join("opaque_dir/replaced.rs"), "v1").unwrap();

        fs::create_dir_all(upper.join("src")).unwrap();
        fs::create_dir_all(upper.join("opaque_dir")).unwrap();
        fs::create_dir_all(upper.join(".git")).unwrap();
        fs::create_dir_all(upper.join("target/debug")).unwrap();
        fs::create_dir_all(upper.join("crates/a/target")).unwrap();

        // Unchanged copy-up should NOT be reported.
        fs::write(upper.join("src/copied_up_same.rs"), "identical").unwrap();
        // Modified file.
        fs::write(upper.join("src/modified.rs"), "new").unwrap();
        // Added file.
        fs::write(upper.join("src/added.rs"), "fresh").unwrap();
        // Whiteout single file.
        fs::write(upper.join("src/.wh.deleted.rs"), "").unwrap();
        // Whiteout non-existent base file (no net change).
        fs::write(upper.join("src/.wh.ghost.rs"), "").unwrap();
        // Whiteout entire directory from base.
        fs::write(upper.join(".wh.removed_dir"), "").unwrap();
        // Opaque directory replacing base contents.
        fs::write(upper.join("opaque_dir/.wh..wh..opq"), "").unwrap();
        fs::write(upper.join("opaque_dir/kept_same.rs"), "kept").unwrap();
        fs::write(upper.join("opaque_dir/replaced.rs"), "v2").unwrap();
        fs::write(upper.join("opaque_dir/brand_new.rs"), "new").unwrap();
        // Ignored `.git` and root `target/`.
        fs::write(upper.join(".git/HEAD"), "ref: refs/heads/main").unwrap();
        fs::write(upper.join("target/debug/bin"), "elf").unwrap();
        // Non-root `target` directory IS tracked.
        fs::write(upper.join("crates/a/target/keep.rs"), "tracked").unwrap();

        let ws = Workspace {
            agent: "ov-1".into(),
            base: base.clone(),
            path: merged,
            upper,
            strategy: Strategy::Overlay,
        };

        let got = changed_files(&ws).unwrap();
        assert_eq!(
            got,
            vec![
                PathBuf::from("crates/a/target/keep.rs"),
                PathBuf::from("opaque_dir/brand_new.rs"),
                PathBuf::from("opaque_dir/old_gone.rs"),
                PathBuf::from("opaque_dir/replaced.rs"),
                PathBuf::from("removed_dir/a.rs"),
                PathBuf::from("removed_dir/sub/b.rs"),
                PathBuf::from("src/added.rs"),
                PathBuf::from("src/deleted.rs"),
                PathBuf::from("src/modified.rs"),
            ]
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn copy_tree_apfs_and_copy_fallback_work() {
        let root = tmp("copy-tree-apfs");
        let src = root.join("src_tree");
        fs::create_dir_all(src.join("nested/sub")).unwrap();
        fs::create_dir_all(src.join(".git")).unwrap();
        fs::write(src.join("nested/sub/file.txt"), "hello world").unwrap();
        fs::write(src.join(".git/HEAD"), "ignored").unwrap();

        // Copy strategy skips `.git` and copies tree.
        let dst_copy = root.join("dst_copy");
        copy_tree(&src, &dst_copy, Strategy::Copy).unwrap();
        assert_eq!(
            fs::read_to_string(dst_copy.join("nested/sub/file.txt")).unwrap(),
            "hello world"
        );
        assert!(!dst_copy.join(".git").exists());

        // Fallback classifier handles EXDEV/ENOTSUP/EEXIST cleanly.
        assert!(is_clonefile_fallback(&io::Error::new(
            io::ErrorKind::AlreadyExists,
            "exists"
        )));
        assert!(is_clonefile_fallback(&io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported"
        )));

        #[cfg(target_os = "macos")]
        {
            // Direct O(1) dir clonefile when no `.git` is present (and with pre-existing empty dst).
            let clean_src = root.join("clean_src");
            fs::create_dir_all(clean_src.join("a/b")).unwrap();
            fs::write(clean_src.join("a/b/data.txt"), "apfs-payload").unwrap();

            let empty_dst = root.join("dst_apfs_empty");
            fs::create_dir_all(&empty_dst).unwrap();
            copy_tree(&clean_src, &empty_dst, Strategy::Apfs).unwrap();
            assert_eq!(
                fs::read_to_string(empty_dst.join("a/b/data.txt")).unwrap(),
                "apfs-payload"
            );

            // Mutating clone must NOT mutate source (CoW isolation).
            fs::write(empty_dst.join("a/b/data.txt"), "mutated").unwrap();
            assert_eq!(
                fs::read_to_string(clean_src.join("a/b/data.txt")).unwrap(),
                "apfs-payload"
            );

            // APFS clone with `.git` present excludes `.git` while cloning sibling dirs.
            let dst_apfs_git = root.join("dst_apfs_git");
            copy_tree(&src, &dst_apfs_git, Strategy::Apfs).unwrap();
            assert!(!dst_apfs_git.join(".git").exists());
            assert_eq!(
                fs::read_to_string(dst_apfs_git.join("nested/sub/file.txt")).unwrap(),
                "hello world"
            );

            // Explicit macOS errno checks for EXDEV (18), ENOTSUP (45), EEXIST (17).
            assert!(is_clonefile_fallback(&io::Error::from_raw_os_error(17)));
            assert!(is_clonefile_fallback(&io::Error::from_raw_os_error(18)));
            assert!(is_clonefile_fallback(&io::Error::from_raw_os_error(45)));
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn checkpoint_store_publish_clone_discard_prune_and_immutability() {
        let root = tmp("ckpt-store");
        let src = root.join("src");
        fs::create_dir_all(src.join("src")).unwrap();
        fs::create_dir_all(src.join("target/debug")).unwrap();
        fs::write(src.join("src/lib.rs"), "pub fn v1() {}").unwrap();
        let artifact = src.join("target/debug/warm.d");
        fs::write(&artifact, "warm-artifact").unwrap();

        // Pin an older mtime on the warm artifact to verify mtime preservation.
        #[cfg(unix)]
        let expected_mtime = {
            use std::os::unix::fs::MetadataExt;
            set_unix_mtime(&artifact, 1_700_000_123, 456_789_000);
            let pinned = fs::symlink_metadata(&artifact).unwrap();
            (pinned.mtime(), pinned.mtime_nsec())
        };

        for (label, store) in [
            (
                "copy",
                CheckpointStore::new(root.join("store-copy"), Strategy::Copy),
            ),
            ("auto", CheckpointStore::auto(root.join("store-auto"))),
        ] {
            #[cfg(target_os = "macos")]
            if label == "auto" {
                assert_eq!(store.strategy(), Strategy::Apfs);
            }

            // Invalid keys rejected.
            assert!(store.publish_checkpoint("", &src).is_err());
            assert!(store.publish_checkpoint("..", &src).is_err());

            // Publish includes warm `target/` artifacts and sanitizes keys.
            let ckpt1 = store.publish_checkpoint("refs/heads/main", &src).unwrap();
            assert!(ckpt1.is_dir());
            assert_eq!(
                fs::read_to_string(ckpt1.join("target/debug/warm.d")).unwrap(),
                "warm-artifact"
            );

            // Idempotency & immutability: mutating `src` and re-publishing same key
            // returns the original checkpoint untouched.
            fs::write(src.join("src/lib.rs"), "pub fn v2_mutated() {}").unwrap();
            let ckpt1_again = store.publish_checkpoint("refs/heads/main", &src).unwrap();
            assert_eq!(ckpt1, ckpt1_again);
            assert_eq!(
                fs::read_to_string(ckpt1.join("src/lib.rs")).unwrap(),
                "pub fn v1() {}"
            );

            // Publish a second key with v2.
            let ckpt2 = store.publish_checkpoint("sha-0002", &src).unwrap();
            assert_eq!(
                fs::read_to_string(ckpt2.join("src/lib.rs")).unwrap(),
                "pub fn v2_mutated() {}"
            );

            // Clone checkout to a new directory and verify mtime preservation + isolation.
            let checkout = root.join(format!("checkout-{label}"));
            store.clone_checkout("refs/heads/main", &checkout).unwrap();
            assert_eq!(
                fs::read_to_string(checkout.join("src/lib.rs")).unwrap(),
                "pub fn v1() {}"
            );
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let cloned_meta =
                    fs::symlink_metadata(checkout.join("target/debug/warm.d")).unwrap();
                assert_eq!(
                    (cloned_meta.mtime(), cloned_meta.mtime_nsec()),
                    expected_mtime,
                    "mtime must be preserved for {label}"
                );
            }

            // Mutating checkout does NOT affect checkpoint.
            fs::write(checkout.join("src/lib.rs"), "worker edit").unwrap();
            assert_eq!(
                fs::read_to_string(ckpt1.join("src/lib.rs")).unwrap(),
                "pub fn v1() {}"
            );

            // Non-empty destination is rejected by clone_checkout.
            assert!(store.clone_checkout("refs/heads/main", &checkout).is_err());

            // Discard checkout removes checkout cleanly without touching checkpoint.
            CheckpointStore::discard_checkout(&checkout).unwrap();
            assert!(!checkout.exists());
            assert!(ckpt1.is_dir());
            // Idempotent discard on missing path.
            CheckpointStore::discard_checkout(&checkout).unwrap();

            // Prune removes everything except kept keys.
            let staging_keep = store.root().join(".tmp-inflight-1");
            fs::create_dir_all(&staging_keep).unwrap();
            store.prune_except(&["sha-0002"]).unwrap();
            assert!(!ckpt1.exists());
            assert!(ckpt2.is_dir());
            assert!(staging_keep.is_dir());
            assert_eq!(
                store.list_checkpoints().unwrap(),
                vec!["sha-0002".to_owned()]
            );

            // Restore src for next loop iteration.
            fs::write(src.join("src/lib.rs"), "pub fn v1() {}").unwrap();
        }

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rebase_cargo_paths_rewrites_text_skips_binaries_and_preserves_mtimes() {
        let root = tmp("rebase-cargo");
        let target = root.join("target");
        let old_root = Path::new("/old/workspace/root");
        let new_root = Path::new("/new/checkout/lane-3");

        fs::create_dir_all(target.join("debug/.fingerprint/mycrate-abc")).unwrap();
        fs::create_dir_all(target.join("debug/deps")).unwrap();
        fs::create_dir_all(target.join("debug/build/mycrate-123")).unwrap();
        fs::create_dir_all(target.join("debug/incremental/sess")).unwrap();

        // 1. Fingerprint JSON (should be rewritten, preserving path boundaries).
        let fp_json = target.join("debug/.fingerprint/mycrate-abc/lib-mycrate.json");
        fs::write(
            &fp_json,
            r#"{"local":[{"CheckDepInfo":{"dep_info":"/old/workspace/root/target/debug/.fingerprint/mycrate-abc/dep-lib-mycrate"}}],"other":"/old/workspace/root-sibling/keep.rs"}"#,
        )
        .unwrap();

        // 2. Cargo binary `dep-lib-*` file containing NUL bytes + path (MUST NOT be modified).
        let dep_bin = target.join("debug/.fingerprint/mycrate-abc/dep-lib-mycrate");
        let dep_bin_bytes = b"\x01\x00\x00\x00\xff\x01/old/workspace/root/src/lib.rs\x00";
        fs::write(&dep_bin, dep_bin_bytes).unwrap();

        // 3. Dep-info `.d` file (should be rewritten).
        let dep_d = target.join("debug/deps/mycrate-abc.d");
        fs::write(
            &dep_d,
            "/old/workspace/root/target/debug/deps/libmycrate.rlib: /old/workspace/root/src/lib.rs\n",
        )
        .unwrap();

        // 4. Build script `output` text file (should be rewritten).
        let build_out = target.join("debug/build/mycrate-123/output");
        fs::write(
            &build_out,
            "cargo:rerun-if-changed=/old/workspace/root/build.rs\n",
        )
        .unwrap();

        // 5. Binary artifacts (`.rlib`, `.rmeta`, `.o`, extensionless executable, `incremental/`).
        let rlib = target.join("debug/deps/libmycrate-abc.rlib");
        let rlib_bytes = b"!<arch>\n/old/workspace/root/fake-rlib-bytes";
        fs::write(&rlib, rlib_bytes).unwrap();

        let exe = target.join("debug/mybin");
        let exe_bytes = b"ELF/old/workspace/root/fake-bin";
        fs::write(&exe, exe_bytes).unwrap();

        let inc = target.join("debug/incremental/sess/query.json");
        fs::write(&inc, r#"{"path":"/old/workspace/root/ignored"}"#).unwrap();

        // 6. Add enough `.d` files to exercise bounded parallel worker threads (>= 16 files).
        let mut extra_d = Vec::new();
        for i in 0..24 {
            let p = target.join(format!("debug/deps/crate_{i:02}.d"));
            fs::write(&p, format!("/old/workspace/root/src/mod_{i}.rs:\n")).unwrap();
            extra_d.push(p);
        }

        // Pin deterministic older mtimes on rewritten files to verify mtime preservation.
        #[cfg(unix)]
        let pinned_times = {
            use std::os::unix::fs::MetadataExt;
            let targets = [&fp_json, &dep_d, &build_out];
            for (idx, p) in targets.iter().enumerate() {
                set_unix_mtime(p, 1_700_100_000 + idx as i64, 123_456_000);
            }
            targets
                .iter()
                .map(|p| {
                    let m = fs::symlink_metadata(p).unwrap();
                    (m.mtime(), m.mtime_nsec())
                })
                .collect::<Vec<_>>()
        };

        let stats = rebase_cargo_paths(old_root, new_root, &target).unwrap();
        assert_eq!(stats.files_scanned, 27);
        assert_eq!(stats.files_rewritten, 27);
        // 1 in fp_json + 2 in dep_d + 1 in build_out + 24 in extra_d = 28 occurrences.
        assert_eq!(stats.bytes_replaced, 28 * "/old/workspace/root".len());

        // Verify rewrites & boundary safety.
        let fp_after = fs::read_to_string(&fp_json).unwrap();
        assert!(fp_after.contains("/new/checkout/lane-3/target/debug/.fingerprint"));
        assert!(fp_after.contains("/old/workspace/root-sibling/keep.rs"));

        let d_after = fs::read_to_string(&dep_d).unwrap();
        assert_eq!(
            d_after,
            "/new/checkout/lane-3/target/debug/deps/libmycrate.rlib: /new/checkout/lane-3/src/lib.rs\n"
        );

        assert_eq!(
            fs::read_to_string(&build_out).unwrap(),
            "cargo:rerun-if-changed=/new/checkout/lane-3/build.rs\n"
        );
        for (i, p) in extra_d.iter().enumerate() {
            assert_eq!(
                fs::read_to_string(p).unwrap(),
                format!("/new/checkout/lane-3/src/mod_{i}.rs:\n")
            );
        }

        // Verify binaries and incremental cache were untouched.
        assert_eq!(fs::read(&dep_bin).unwrap(), dep_bin_bytes);
        assert_eq!(fs::read(&rlib).unwrap(), rlib_bytes);
        assert_eq!(fs::read(&exe).unwrap(), exe_bytes);
        assert_eq!(
            fs::read_to_string(&inc).unwrap(),
            r#"{"path":"/old/workspace/root/ignored"}"#
        );

        // Verify exact mtimes were preserved!
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            for (p, expected) in [&fp_json, &dep_d, &build_out].iter().zip(pinned_times) {
                let m = fs::symlink_metadata(p).unwrap();
                assert_eq!((m.mtime(), m.mtime_nsec()), expected);
            }
        }

        // Re-running with identical paths or missing target dir is a fast no-op.
        assert_eq!(
            rebase_cargo_paths(new_root, new_root, &target).unwrap(),
            RebaseStats::default()
        );
        assert_eq!(
            rebase_cargo_paths(old_root, new_root, &root.join("missing")).unwrap(),
            RebaseStats::default()
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn rebase_cargo_paths_handles_json_escaped_paths() {
        let root = tmp("rebase-json-esc");
        let target = root.join("target");
        fs::create_dir_all(target.join("debug/.fingerprint/win-1")).unwrap();
        let fp = target.join("debug/.fingerprint/win-1/lib-win.json");
        fs::write(
            &fp,
            r#"{"root":"C:\\old\\ws\\project\\src\\lib.rs","keep":"C:\\old\\ws\\project-2\\x.rs"}"#,
        )
        .unwrap();

        let stats = rebase_cargo_paths(
            Path::new(r"C:\old\ws\project"),
            Path::new(r"C:\new\lane\project"),
            &target,
        )
        .unwrap();
        assert_eq!(stats.files_scanned, 1);
        assert_eq!(stats.files_rewritten, 1);
        let after = fs::read_to_string(&fp).unwrap();
        assert_eq!(
            after,
            r#"{"root":"C:\\new\\lane\\project\\src\\lib.rs","keep":"C:\\old\\ws\\project-2\\x.rs"}"#
        );
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn checkpoint_store_concurrent_publish_and_empty_dst_checkout() {
        let root = tmp("ckpt-race");
        let src = root.join("src");
        fs::create_dir_all(src.join("src")).unwrap();
        fs::write(src.join("src/main.rs"), "fn main() {}").unwrap();

        let store = CheckpointStore::auto(root.join("store"));
        let results: Vec<PathBuf> = std::thread::scope(|s| {
            let mut handles = Vec::new();
            for _ in 0..4 {
                let store = &store;
                let src = &src;
                handles.push(s.spawn(move || store.publish_checkpoint("race-key", src).unwrap()));
            }
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });

        let expected = store.checkpoint_path("race-key").unwrap();
        for p in results {
            assert_eq!(p, expected);
        }
        assert_eq!(
            store.list_checkpoints().unwrap(),
            vec!["race-key".to_owned()]
        );

        // Cloning into an already-existing empty directory succeeds cleanly.
        let empty_dst = root.join("empty-dst");
        fs::create_dir_all(&empty_dst).unwrap();
        store.clone_checkout("race-key", &empty_dst).unwrap();
        assert_eq!(
            fs::read_to_string(empty_dst.join("src/main.rs")).unwrap(),
            "fn main() {}"
        );

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn workspace_manager_apfs_round_trip() {
        let root = tmp("wm-apfs");
        let base = root.join("base");
        fs::create_dir_all(base.join("src")).unwrap();
        fs::write(base.join("src/lib.rs"), "pub const X: i32 = 1;").unwrap();

        let mgr = WorkspaceManager::new(root.join("ws"));
        let ws = mgr.create("apfs-agent", &base, Strategy::Apfs).unwrap();
        assert_eq!(ws.strategy, Strategy::Apfs);
        assert!(changed_files(&ws).unwrap().is_empty());

        let reopened = mgr.open("apfs-agent", &base).unwrap();
        assert_eq!(reopened.strategy, Strategy::Apfs);

        fs::write(ws.path.join("src/lib.rs"), "pub const X: i32 = 2;").unwrap();
        assert_eq!(
            changed_files(&ws).unwrap(),
            vec![PathBuf::from("src/lib.rs")]
        );
        assert_eq!(
            fs::read_to_string(base.join("src/lib.rs")).unwrap(),
            "pub const X: i32 = 1;"
        );

        mgr.destroy(&ws).unwrap();
        assert!(!ws.path.exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    fn set_unix_mtime(path: &Path, sec: i64, nsec: i64) {
        use std::ffi::{c_char, c_int, CString};
        use std::os::unix::ffi::OsStrExt;

        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        #[cfg(target_os = "macos")]
        const AT_FDCWD: c_int = -2;
        #[cfg(target_os = "linux")]
        const AT_FDCWD: c_int = -100;

        extern "C" {
            fn utimensat(
                dirfd: c_int,
                pathname: *const c_char,
                times: *const Timespec,
                flags: c_int,
            ) -> c_int;
        }
        let c_path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let specs = [
            Timespec {
                tv_sec: sec,
                tv_nsec: nsec,
            },
            Timespec {
                tv_sec: sec,
                tv_nsec: nsec,
            },
        ];
        assert_eq!(
            unsafe { utimensat(AT_FDCWD, c_path.as_ptr(), specs.as_ptr(), 0) },
            0
        );
    }
}
