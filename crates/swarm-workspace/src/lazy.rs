//! Virtual / lazy CoW workspaces scaling past 20–100+ concurrent agents.
//!
//! Three backends are supported behind [`Strategy::Lazy`]:
//! 1. Unprivileged `fuse-overlayfs` mount on Linux when `fuse-overlayfs` is on
//!    `PATH` and permitted (one mount per workspace).
//! 2. Linux kernel OverlayFS with `userxattr` in the current mount namespace when
//!    already permitted and `fuse-overlayfs` is absent or fails.
//! 3. Sealed-base CoW snapshot + metadata-indexed manifest (`manifest.tsv`):
//!    materializes a shared snapshot, then uses APFS clones, Linux reflinks or
//!    independent copies and compares metadata against
//!    `manifest.tsv` without reading unchanged file contents.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::process::{Command, Stdio};

use crate::{
    clonefile_raw, copy_link, is_clonefile_fallback, nofollow, require_directory, Strategy,
};

const BASES_DIR: &str = ".lazy-bases";
const MANIFEST_FILE: &str = "manifest.tsv";
const BASE_TREE_DIR: &str = "tree";
pub(crate) const FUSE_MARKER: &str = "lazy-fuse";
pub(crate) const KERNEL_OVERLAY_MARKER: &str = "lazy-overlay";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LazyOverlayKind {
    Fuse,
    Kernel,
}

impl LazyOverlayKind {
    pub(crate) fn marker(self) -> &'static str {
        match self {
            Self::Fuse => FUSE_MARKER,
            Self::Kernel => KERNEL_OVERLAY_MARKER,
        }
    }
}

/// Metadata record for one entry in the sealed base snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestEntry {
    pub kind: char, // 'f' regular file, 'l' symlink
    pub len: u64,
    pub mtime_sec: i64,
    pub mtime_nsec: i64,
    pub mode: u32,
    pub link_target: String,
}

fn fnv1a_hex(bytes: &[u8]) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// Deterministic content key for `base` based on its canonical path and directory
/// mtime/inode identity.
pub fn base_key(base: &Path) -> io::Result<String> {
    let canon = base.canonicalize()?;
    let meta = fs::symlink_metadata(&canon)?;
    #[cfg(unix)]
    let sig = {
        use std::os::unix::fs::MetadataExt;
        format!(
            "{}:{}:{}:{}:{}",
            canon.to_string_lossy(),
            meta.dev(),
            meta.ino(),
            meta.mtime(),
            meta.mtime_nsec()
        )
    };
    #[cfg(not(unix))]
    let sig = canon.to_string_lossy().into_owned();
    Ok(fnv1a_hex(sig.as_bytes()))
}

/// Whether `fuse-overlayfs` is available on Linux.
#[cfg(target_os = "linux")]
fn has_fuse_overlayfs() -> bool {
    Command::new("fuse-overlayfs")
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(not(target_os = "linux"))]
fn has_fuse_overlayfs() -> bool {
    false
}

/// Materialize (if missing) the shared sealed base snapshot and metadata manifest
/// under `<root>/.lazy-bases/<key>/`.
pub fn ensure_lazy_base(root: &Path, base: &Path) -> io::Result<(PathBuf, PathBuf)> {
    require_directory(base)?;
    let key = base_key(base)?;
    let base_dir = root.join(BASES_DIR).join(&key);
    let base_tree = base_dir.join(BASE_TREE_DIR);
    let manifest_path = base_dir.join(MANIFEST_FILE);

    if base_tree.is_dir() && manifest_path.is_file() {
        return Ok((base_tree, manifest_path));
    }

    fs::create_dir_all(root.join(BASES_DIR))?;
    let stage = root
        .join(BASES_DIR)
        .join(format!(".tmp-{key}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage)?;

    let stage_tree = stage.join(BASE_TREE_DIR);
    let stage_manifest = stage.join(MANIFEST_FILE);

    let result = (|| -> io::Result<()> {
        let strategy = if cfg!(target_os = "macos") {
            Strategy::Apfs
        } else {
            Strategy::Copy
        };
        crate::copy_tree(base, &stage_tree, strategy)?;
        let mut entries = BTreeMap::new();
        index_tree(&stage_tree, Path::new(""), &mut entries)?;
        write_manifest(&stage_manifest, &entries)?;
        Ok(())
    })();

    if let Err(err) = result {
        let _ = fs::remove_dir_all(&stage);
        return Err(err);
    }

    match fs::rename(&stage, &base_dir) {
        Ok(()) => Ok((base_tree, manifest_path)),
        Err(err) => {
            let _ = fs::remove_dir_all(&stage);
            if base_tree.is_dir() && manifest_path.is_file() {
                Ok((base_tree, manifest_path))
            } else {
                Err(err)
            }
        }
    }
}

/// Create a lazy workspace at `ws_dir` from `base`.
///
/// Uses `fuse-overlayfs` on Linux if available and mount succeeds, falls back
/// to Linux kernel OverlayFS (`userxattr`) if already permitted, and otherwise
/// creates a cloned or copied tree backed by `ensure_lazy_base`.
pub fn create_lazy_workspace(root: &Path, ws_dir: &Path, base: &Path) -> io::Result<bool> {
    if crate::WorkspaceManager::new(root)
        .check_overlay(base)
        .is_ok()
    {
        if has_fuse_overlayfs() && try_mount_fuse_overlay(ws_dir, base)? {
            return Ok(true);
        }
        if try_mount_kernel_overlay(ws_dir, base)? {
            return Ok(true);
        }
    }

    let (base_tree, manifest_path) = ensure_lazy_base(root, base)?;
    let tree = ws_dir.join("tree");
    clone_or_reflink_tree(&base_tree, &tree)?;

    // Record the base key & manifest path in `lazy` control file.
    let key = base_key(base)?;
    let mut meta = File::create(ws_dir.join("lazy"))?;
    writeln!(meta, "key={key}")?;
    writeln!(meta, "manifest={}", manifest_path.display())?;
    Ok(false)
}

#[cfg(target_os = "linux")]
fn try_mount_fuse_overlay(ws_dir: &Path, base: &Path) -> io::Result<bool> {
    try_mount_overlay_with(
        ws_dir,
        base,
        LazyOverlayKind::Fuse,
        |base, upper, work, merged| {
            let opts = format!(
                "lowerdir={},upperdir={},workdir={}",
                base.display(),
                upper.display(),
                work.display()
            );
            Command::new("fuse-overlayfs")
                .args(["-o", &opts])
                .arg(merged)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        },
        crate::mounted,
        run_unmount_cmd,
    )
}

#[cfg(not(target_os = "linux"))]
fn try_mount_fuse_overlay(_ws_dir: &Path, _base: &Path) -> io::Result<bool> {
    Ok(false)
}

#[cfg(target_os = "linux")]
fn try_mount_kernel_overlay(ws_dir: &Path, base: &Path) -> io::Result<bool> {
    try_mount_overlay_with(
        ws_dir,
        base,
        LazyOverlayKind::Kernel,
        |base, upper, work, merged| {
            let opts = format!(
                "lowerdir={},upperdir={},workdir={},userxattr",
                base.display(),
                upper.display(),
                work.display()
            );
            Command::new("mount")
                .args(["-t", "overlay", "overlay", "-o", &opts])
                .arg(merged)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        },
        crate::mounted,
        run_unmount_cmd,
    )
}

#[cfg(not(target_os = "linux"))]
fn try_mount_kernel_overlay(_ws_dir: &Path, _base: &Path) -> io::Result<bool> {
    Ok(false)
}

#[cfg(any(target_os = "linux", test))]
fn try_mount_overlay_with<M, F, U>(
    ws_dir: &Path,
    base: &Path,
    kind: LazyOverlayKind,
    run_mount: M,
    is_mounted: F,
    run_unmount: U,
) -> io::Result<bool>
where
    M: FnOnce(&Path, &Path, &Path, &Path) -> bool,
    F: Fn(&Path) -> io::Result<bool>,
    U: FnMut(&str, &[&str], &Path) -> io::Result<()>,
{
    if crate::validate_overlay_paths(&[ws_dir, base], base).is_err() {
        return Ok(false);
    }
    let upper = ws_dir.join("upper");
    let work = ws_dir.join("work");
    let merged = ws_dir.join("merged");
    let mut created = Vec::with_capacity(3);
    for sub in [&upper, &work, &merged] {
        if let Err(err) = fs::create_dir(sub) {
            remove_empty_dirs(&created);
            return Err(err);
        }
        created.push(sub.clone());
    }

    let cmd_ok = run_mount(base, &upper, &work, &merged);
    match is_mounted(&merged) {
        Ok(true) if cmd_ok => {
            if let Err(err) = File::create_new(ws_dir.join(kind.marker())) {
                return match unmount_overlay_path(kind, &merged, &is_mounted, run_unmount) {
                    Ok(()) => {
                        remove_empty_dirs(&created);
                        Err(err)
                    }
                    Err(uerr) => Err(io::Error::other(format!(
                        "{err}; cleanup unmount of {} failed: {uerr}",
                        merged.display()
                    ))),
                };
            }
            Ok(true)
        }
        Ok(true) => Err(io::Error::other(format!(
            "overlay mount command failed but {} is mounted; refusing to remove or fall back",
            merged.display()
        ))),
        Ok(false) => {
            fs::remove_dir(&merged)?;
            remove_empty_dirs(&created[..2]);
            Ok(false)
        }
        Err(err) if cmd_ok => Err(io::Error::other(format!(
            "overlay mount command succeeded but mount state of {} could not be verified: {err}",
            merged.display()
        ))),
        Err(_) => {
            // Even without mountpoint(1), a busy mount cannot be rmdir'd.
            fs::remove_dir(&merged)?;
            remove_empty_dirs(&created[..2]);
            Ok(false)
        }
    }
}

#[cfg(any(target_os = "linux", test))]
fn remove_empty_dirs(dirs: &[PathBuf]) {
    for dir in dirs.iter().rev() {
        // Only remove empty directories; never recurse into a possible mount.
        let _ = fs::remove_dir(dir);
    }
}

/// Unmount a `fuse-overlayfs` or kernel overlay lazy workspace if applicable.
pub fn unmount_lazy_fuse(ws_dir: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        unmount_lazy_fuse_with(ws_dir, crate::mounted, run_unmount_cmd)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = check_lazy_overlay_paths(ws_dir)?;
        Ok(())
    }
}

pub(crate) fn lazy_overlay_kind(ws_dir: &Path) -> io::Result<Option<LazyOverlayKind>> {
    let mut found = None;
    for kind in [LazyOverlayKind::Fuse, LazyOverlayKind::Kernel] {
        let marker = ws_dir.join(kind.marker());
        match fs::symlink_metadata(&marker) {
            Ok(meta) if meta.file_type().is_symlink() => {
                return Err(crate::invalid(&format!(
                    "refusing to follow symlink at {} marker: {}",
                    kind.marker(),
                    marker.display()
                )));
            }
            Ok(meta) if !meta.is_file() => {
                return Err(crate::invalid(&format!(
                    "{} marker is not a regular file: {}",
                    kind.marker(),
                    marker.display()
                )));
            }
            Ok(_) => {
                if found.is_some() {
                    return Err(crate::invalid(&format!(
                        "conflicting lazy overlay markers in {}",
                        ws_dir.display()
                    )));
                }
                found = Some(kind);
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(io::Error::new(
                    err.kind(),
                    format!(
                        "could not inspect {} marker {}: {err}",
                        kind.marker(),
                        marker.display()
                    ),
                ));
            }
        }
    }
    Ok(found)
}

fn check_lazy_overlay_paths(ws_dir: &Path) -> io::Result<Option<(LazyOverlayKind, PathBuf)>> {
    let Some(kind) = lazy_overlay_kind(ws_dir)? else {
        return Ok(None);
    };

    let merged = ws_dir.join("merged");
    match fs::symlink_metadata(&merged) {
        Ok(meta) if meta.file_type().is_symlink() => Err(crate::invalid(&format!(
            "refusing to follow symlink at {} mount: {}",
            kind.marker(),
            merged.display()
        ))),
        Ok(meta) if !meta.is_dir() => Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!(
                "{} mount path is not a directory: {}",
                kind.marker(),
                merged.display()
            ),
        )),
        Ok(_) => Ok(Some((kind, merged))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(io::Error::new(
            err.kind(),
            format!(
                "could not inspect {} mount {}: {err}",
                kind.marker(),
                merged.display()
            ),
        )),
    }
}

#[cfg(any(target_os = "linux", test))]
fn unmount_lazy_fuse_with<F, G>(ws_dir: &Path, is_mounted: F, run_unmount: G) -> io::Result<()>
where
    F: Fn(&Path) -> io::Result<bool>,
    G: FnMut(&str, &[&str], &Path) -> io::Result<()>,
{
    let Some((kind, merged)) = check_lazy_overlay_paths(ws_dir)? else {
        return Ok(());
    };
    unmount_overlay_path(kind, &merged, is_mounted, run_unmount)
}

#[cfg(any(target_os = "linux", test))]
fn unmount_overlay_path<F, G>(
    kind: LazyOverlayKind,
    merged: &Path,
    is_mounted: F,
    mut run_unmount: G,
) -> io::Result<()>
where
    F: Fn(&Path) -> io::Result<bool>,
    G: FnMut(&str, &[&str], &Path) -> io::Result<()>,
{
    let state_err = match is_mounted(merged) {
        Ok(false) => return Ok(()),
        Ok(true) => None,
        Err(err) => Some(err),
    };

    let programs: &[(&str, &[&str])] = match kind {
        LazyOverlayKind::Fuse => &[
            ("fusermount3", &["-u"][..]),
            ("fusermount", &["-u"][..]),
            ("umount", &[][..]),
        ],
        LazyOverlayKind::Kernel => &[("umount", &[][..])],
    };

    let mut failures = Vec::new();
    for &(program, args) in programs {
        match run_unmount(program, args, merged) {
            Ok(()) => match is_mounted(merged) {
                Ok(false) => return Ok(()),
                Ok(true) => failures.push(format!(
                    "{program}: command succeeded but mount is still active"
                )),
                Err(err) => failures.push(format!(
                    "{program}: command succeeded but mount state check failed: {err}"
                )),
            },
            Err(err) => failures.push(format!("{program}: {err}")),
        }
    }

    let details = failures.join("; ");
    if let Some(state_err) = state_err {
        return Err(io::Error::other(format!(
            "could not unmount {} workspace {}: {details}; mount state could not be determined: {state_err}",
            kind.marker(),
            merged.display()
        )));
    }
    match is_mounted(merged) {
        Ok(false) => Ok(()),
        Ok(true) => Err(io::Error::other(format!(
            "could not unmount {} workspace {}: mount is still active ({details})",
            kind.marker(),
            merged.display()
        ))),
        Err(err) => Err(io::Error::other(format!(
            "could not unmount {} workspace {}: {details}; mount state check failed: {err}",
            kind.marker(),
            merged.display()
        ))),
    }
}

#[cfg(target_os = "linux")]
fn run_unmount_cmd(program: &str, args: &[&str], merged: &Path) -> io::Result<()> {
    let status = Command::new(program).args(args).arg(merged).status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(status.to_string()))
    }
}

/// Clone `base_tree` to `dst_tree` using O(1) APFS `clonefile`, Linux `FICLONE`
/// reflink, or independent copy fallback.
fn clone_or_reflink_tree(base_tree: &Path, dst_tree: &Path) -> io::Result<()> {
    if cfg!(target_os = "macos") {
        match clonefile_raw(base_tree, dst_tree) {
            Ok(()) => return Ok(()),
            Err(err) if is_clonefile_fallback(&err) => {}
            Err(err) => return Err(err),
        }
    }
    copy_or_reflink_recursive(base_tree, dst_tree)
}

fn copy_or_reflink_recursive(src: &Path, dst: &Path) -> io::Result<()> {
    nofollow::create_private_dir(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let name = entry.file_name();
        let src_p = entry.path();
        let dst_p = dst.join(&name);
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_or_reflink_recursive(&src_p, &dst_p)?;
        } else if kind.is_symlink() {
            copy_link(&src_p, &dst_p)?;
        } else if kind.is_file() {
            clone_or_reflink_file(&src_p, &dst_p)?;
        }
    }
    Ok(())
}

fn clone_or_reflink_file(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        if clonefile_raw(src, dst).is_ok() {
            return Ok(());
        }
    }
    #[cfg(target_os = "linux")]
    {
        if try_ficlone(src, dst).is_ok() {
            let meta = fs::symlink_metadata(src)?;
            let times = crate::times::read_file_times(&meta);
            let _ = crate::times::set_file_times(dst, times);
            return Ok(());
        }
    }
    copy_lazy_file(src, dst)
}

// Even a read-only hardlink lets the owner chmod and mutate the shared inode.
fn copy_lazy_file(src: &Path, dst: &Path) -> io::Result<()> {
    let mut input = nofollow::open_regular_no_follow(src)?;
    let meta = input.metadata()?;
    let times = crate::times::read_file_times(&meta);
    let mut output = nofollow::create_no_follow(dst)?;
    io::copy(&mut input, &mut output)?;
    output.set_permissions(meta.permissions())?;
    let _ = crate::times::set_file_times(dst, times);
    Ok(())
}

#[cfg(target_os = "linux")]
fn try_ficlone(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::raw::{c_int, c_ulong};
    use std::os::unix::io::AsRawFd;

    // `_IOW(0x94, 9, int)` = `0x40049409` on Linux across x86_64/aarch64/etc.
    const FICLONE: c_ulong = 0x4004_9409;
    extern "C" {
        fn ioctl(fd: c_int, request: c_ulong, ...) -> c_int;
    }

    let src_f = nofollow::open_regular_no_follow(src)?;
    let dst_f = nofollow::create_no_follow(dst)?;
    let rc = unsafe { ioctl(dst_f.as_raw_fd(), FICLONE, src_f.as_raw_fd()) };
    if rc == 0 {
        dst_f.set_permissions(src_f.metadata()?.permissions())?;
        Ok(())
    } else {
        let err = io::Error::last_os_error();
        let _ = fs::remove_file(dst);
        Err(err)
    }
}

/// Fast change detection for `Strategy::Lazy` comparing `(len, mtime, mode, target)`
/// against `<root>/.lazy-bases/<key>/manifest.tsv` without reading unchanged files.
pub fn changed_files_lazy(ws_dir: &Path, tree: &Path) -> io::Result<Vec<PathBuf>> {
    let meta_text = fs::read_to_string(ws_dir.join("lazy"))?;
    let manifest_path = meta_text
        .lines()
        .find_map(|l| l.strip_prefix("manifest="))
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("lazy workspace metadata missing manifest path"))?;
    let base_entries = read_manifest(&manifest_path)?;
    let mut cur_entries = BTreeMap::new();
    index_tree(tree, Path::new(""), &mut cur_entries)?;

    let mut changed = BTreeSet::new();
    for (rel, base_m) in &base_entries {
        match cur_entries.get(rel) {
            Some(cur_m) if cur_m == base_m => {}
            _ => {
                changed.insert(PathBuf::from(rel));
            }
        }
    }
    for rel in cur_entries.keys() {
        if !base_entries.contains_key(rel) {
            changed.insert(PathBuf::from(rel));
        }
    }
    Ok(changed.into_iter().collect())
}

fn index_tree(
    root: &Path,
    relative: &Path,
    out: &mut BTreeMap<String, ManifestEntry>,
) -> io::Result<()> {
    let dir = if relative.as_os_str().is_empty() {
        root.to_path_buf()
    } else {
        root.join(relative)
    };
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if name == ".git" || (relative.as_os_str().is_empty() && name == "target") {
            continue;
        }
        let rel = relative.join(&name);
        let full = entry.path();
        let meta = fs::symlink_metadata(&full)?;
        if meta.is_dir() {
            index_tree(root, &rel, out)?;
            continue;
        }
        let rel_str = rel.to_string_lossy().replace('\t', " ");
        #[cfg(unix)]
        let (mtime_sec, mtime_nsec, mode) = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            (
                meta.mtime(),
                meta.mtime_nsec(),
                meta.permissions().mode() & 0o777,
            )
        };
        #[cfg(not(unix))]
        let (mtime_sec, mtime_nsec, mode) = (0i64, 0i64, 0o644u32);

        if meta.is_symlink() {
            let target = fs::read_link(&full)?.to_string_lossy().into_owned();
            out.insert(
                rel_str,
                ManifestEntry {
                    kind: 'l',
                    len: 0,
                    mtime_sec,
                    mtime_nsec,
                    mode: 0o777,
                    link_target: target,
                },
            );
        } else if meta.is_file() {
            out.insert(
                rel_str,
                ManifestEntry {
                    kind: 'f',
                    len: meta.len(),
                    mtime_sec,
                    mtime_nsec,
                    mode,
                    link_target: String::new(),
                },
            );
        }
    }
    Ok(())
}

fn write_manifest(path: &Path, entries: &BTreeMap<String, ManifestEntry>) -> io::Result<()> {
    let mut out = String::new();
    for (rel, e) in entries {
        use std::fmt::Write;
        let _ = writeln!(
            out,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            rel, e.kind, e.len, e.mtime_sec, e.mtime_nsec, e.mode, e.link_target
        );
    }
    fs::write(path, out)
}

fn read_manifest(path: &Path) -> io::Result<BTreeMap<String, ManifestEntry>> {
    let text = fs::read_to_string(path)?;
    let mut out = BTreeMap::new();
    for line in text.lines() {
        let mut parts = line.splitn(7, '\t');
        let (
            Some(rel),
            Some(kind_s),
            Some(len_s),
            Some(sec_s),
            Some(nsec_s),
            Some(mode_s),
            Some(target),
        ) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        )
        else {
            continue;
        };
        let Some(kind) = kind_s.chars().next() else {
            continue;
        };
        let Ok(len) = len_s.parse() else { continue };
        let Ok(mtime_sec) = sec_s.parse() else {
            continue;
        };
        let Ok(mtime_nsec) = nsec_s.parse() else {
            continue;
        };
        let Ok(mode) = mode_s.parse() else { continue };
        out.insert(
            rel.to_owned(),
            ManifestEntry {
                kind,
                len,
                mtime_sec,
                mtime_nsec,
                mode,
                link_target: target.to_owned(),
            },
        );
    }
    Ok(out)
}

#[test]
fn p1_isolation_lazy_copy_keeps_base_and_sibling_independent() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let root = std::env::temp_dir().join(format!(
        "lazy-copy-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root).unwrap();
    let base = root.join("base");
    let worker = root.join("worker");
    let sibling = root.join("sibling");
    fs::write(&base, b"original").unwrap();
    fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
    copy_lazy_file(&base, &worker).unwrap();
    clone_or_reflink_file(&base, &sibling).unwrap();
    for path in [&worker, &sibling] {
        let meta = fs::metadata(path).unwrap();
        assert_ne!(meta.ino(), fs::metadata(&base).unwrap().ino());
        assert_eq!(meta.mode() & 0o777, 0o755);
    }
    fs::write(worker, b"changed").unwrap();
    assert_eq!(fs::read(base).unwrap(), b"original");
    assert_eq!(fs::read(sibling).unwrap(), b"original");
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
mod unmount_tests {
    use super::*;
    use std::cell::Cell;

    fn temp_ws(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lazy-unmount-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn setup_lazy_fuse(ws: &Path) {
        fs::write(ws.join("lazy-fuse"), b"").unwrap();
        fs::create_dir(ws.join("merged")).unwrap();
    }

    #[test]
    fn missing_marker_or_merged_is_noop() {
        let ws = temp_ws("missing");
        let calls = Cell::new(0);
        unmount_lazy_fuse_with(
            &ws,
            |_| {
                calls.set(calls.get() + 1);
                Ok(true)
            },
            |_, _, _| {
                calls.set(calls.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        fs::write(ws.join("lazy-fuse"), b"").unwrap();
        unmount_lazy_fuse_with(
            &ws,
            |_| {
                calls.set(calls.get() + 1);
                Ok(true)
            },
            |_, _, _| {
                calls.set(calls.get() + 1);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(calls.get(), 0);
        fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn rejects_symlink_and_wrong_kind_paths() {
        let ws = temp_ws("unsafe");
        let target_dir = ws.join("real-target");
        let target_file = ws.join("real-file");
        fs::create_dir(&target_dir).unwrap();
        fs::write(&target_file, b"").unwrap();

        // Symlink marker.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target_file, ws.join("lazy-fuse")).unwrap();
            let err = unmount_lazy_fuse_with(
                &ws,
                |_| panic!("must not inspect mount"),
                |_, _, _| panic!("must not unmount"),
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(err.to_string().contains("symlink"));
            fs::remove_file(ws.join("lazy-fuse")).unwrap();
        }

        // Directory marker.
        fs::create_dir(ws.join("lazy-fuse")).unwrap();
        let err = unmount_lazy_fuse_with(
            &ws,
            |_| panic!("must not inspect mount"),
            |_, _, _| panic!("must not unmount"),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("regular file"));
        fs::remove_dir(ws.join("lazy-fuse")).unwrap();

        // Symlink merged directory.
        fs::write(ws.join("lazy-fuse"), b"").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target_dir, ws.join("merged")).unwrap();
            let err = unmount_lazy_fuse_with(
                &ws,
                |_| panic!("must not inspect mount"),
                |_, _, _| panic!("must not unmount"),
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(err.to_string().contains("symlink"));
            fs::remove_file(ws.join("merged")).unwrap();
        }

        // Regular file merged path.
        fs::write(ws.join("merged"), b"").unwrap();
        let err = unmount_lazy_fuse_with(
            &ws,
            |_| panic!("must not inspect mount"),
            |_, _, _| panic!("must not unmount"),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotADirectory);
        assert!(err.to_string().contains("not a directory"));
        fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn already_unmounted_directory_succeeds_without_unmount_commands() {
        let ws = temp_ws("already-unmounted");
        setup_lazy_fuse(&ws);
        let err_called = Cell::new(false);
        unmount_lazy_fuse_with(
            &ws,
            |_| Ok(false),
            |_, _, _| {
                err_called.set(true);
                Err(io::Error::other("should not run"))
            },
        )
        .unwrap();
        assert!(!err_called.get());
        fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn succeeds_when_primary_or_fallback_unmount_succeeds() {
        let ws = temp_ws("fallback-ok");
        setup_lazy_fuse(&ws);
        let unmounted = Cell::new(false);
        let mut ran = Vec::new();
        unmount_lazy_fuse_with(
            &ws,
            |_| Ok(!unmounted.get()),
            |prog, args, path| {
                assert_eq!(path, ws.join("merged"));
                ran.push((prog.to_owned(), args.len()));
                if prog == "umount" {
                    unmounted.set(true);
                    Ok(())
                } else {
                    Err(io::Error::other("busy"))
                }
            },
        )
        .unwrap();
        assert_eq!(
            ran,
            vec![
                ("fusermount3".to_owned(), 1),
                ("fusermount".to_owned(), 1),
                ("umount".to_owned(), 0),
            ]
        );
        fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn fails_when_mount_stays_live_or_state_cannot_be_established() {
        let ws = temp_ws("failures");
        setup_lazy_fuse(&ws);

        // Still active after all commands fail.
        let err = unmount_lazy_fuse_with(
            &ws,
            |_| Ok(true),
            |_, _, _| Err(io::Error::other("exit status: 1")),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("still active"));
        assert!(msg.contains("fusermount3"));
        assert!(msg.contains("umount"));

        // Still active even when unmount command exits 0.
        let err = unmount_lazy_fuse_with(&ws, |_| Ok(true), |_, _, _| Ok(())).unwrap_err();
        assert!(err.to_string().contains("still active"));

        // Unmounted concurrently before re-check succeeds.
        let checks = Cell::new(0);
        unmount_lazy_fuse_with(
            &ws,
            |_| {
                let n = checks.get();
                checks.set(n + 1);
                Ok(n == 0)
            },
            |_, _, _| Err(io::Error::other("not mounted")),
        )
        .unwrap();
        assert_eq!(checks.get(), 2);

        // Initial state check fails and all unmount commands fail.
        let err = unmount_lazy_fuse_with(
            &ws,
            |_| Err(io::Error::other("mountpoint unavailable")),
            |_, _, _| Err(io::Error::other("missing")),
        )
        .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("mount state could not be determined"));
        assert!(msg.contains("mountpoint unavailable"));

        // Initial state check fails, unmount exits 0, but post-unmount check still fails.
        let err = unmount_lazy_fuse_with(
            &ws,
            |_| Err(io::Error::other("mountpoint unavailable")),
            |prog, _, _| {
                if prog == "fusermount3" {
                    Ok(())
                } else {
                    Err(io::Error::other("unused"))
                }
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("mount state check failed"));

        // Initial state check fails, unmount exits 0, and post-unmount check confirms unmounted.
        let unmounted = Cell::new(false);
        unmount_lazy_fuse_with(
            &ws,
            |_| {
                if unmounted.get() {
                    Ok(false)
                } else {
                    Err(io::Error::other("mountpoint unavailable"))
                }
            },
            |prog, _, _| {
                if prog == "fusermount3" {
                    unmounted.set(true);
                    Ok(())
                } else {
                    Err(io::Error::other("unused"))
                }
            },
        )
        .unwrap();

        fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn kernel_overlay_uses_umount_and_verifies_state() {
        let ws = temp_ws("kernel-unmount");
        fs::write(ws.join(KERNEL_OVERLAY_MARKER), b"").unwrap();
        fs::create_dir(ws.join("merged")).unwrap();

        let unmounted = Cell::new(false);
        let mut ran = Vec::new();
        unmount_lazy_fuse_with(
            &ws,
            |_| Ok(!unmounted.get()),
            |prog, args, path| {
                assert_eq!(path, ws.join("merged"));
                ran.push((prog.to_owned(), args.len()));
                unmounted.set(true);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(ran, vec![("umount".to_owned(), 0)]);

        // Conflicting markers are rejected.
        fs::write(ws.join(FUSE_MARKER), b"").unwrap();
        let err = unmount_lazy_fuse_with(
            &ws,
            |_| panic!("must not inspect mount"),
            |_, _, _| panic!("must not unmount"),
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("conflicting"));

        fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn kernel_overlay_mount_validates_paths_and_cleans_only_empty_dirs() {
        let root = temp_ws("kernel-mount");
        let base = root.join("base");
        let ws = root.join("ws");
        fs::create_dir_all(&base).unwrap();
        fs::create_dir_all(&ws).unwrap();

        // Option injection in ws_dir is rejected before running mount.
        let bad_ws = root.join("ws,bad");
        fs::create_dir_all(&bad_ws).unwrap();
        let ok = try_mount_overlay_with(
            &bad_ws,
            &base,
            LazyOverlayKind::Kernel,
            |_, _, _, _| panic!("must not mount with unsafe ws_dir"),
            |_| panic!("must not check mount"),
            |_, _, _| panic!("must not unmount"),
        )
        .unwrap();
        assert!(!ok);

        // Base with `.git` is rejected.
        fs::create_dir(base.join(".git")).unwrap();
        let ok = try_mount_overlay_with(
            &ws,
            &base,
            LazyOverlayKind::Kernel,
            |_, _, _, _| panic!("must not mount with .git base"),
            |_| panic!("must not check mount"),
            |_, _, _| panic!("must not unmount"),
        )
        .unwrap();
        assert!(!ok);
        fs::remove_dir(base.join(".git")).unwrap();

        // Mount command exits 0 but mountpoint check reports false -> fallback, empty dirs removed.
        let ok = try_mount_overlay_with(
            &ws,
            &base,
            LazyOverlayKind::Kernel,
            |_, _, _, _| true,
            |_| Ok(false),
            |_, _, _| panic!("must not unmount"),
        )
        .unwrap();
        assert!(!ok);
        assert!(!ws.join("upper").exists());
        assert!(!ws.join("work").exists());
        assert!(!ws.join("merged").exists());
        assert!(!ws.join(KERNEL_OVERLAY_MARKER).exists());

        // Mount failure with a non-empty scratch dir removes only empty dirs.
        let ok = try_mount_overlay_with(
            &ws,
            &base,
            LazyOverlayKind::Kernel,
            |_, upper, _, _| {
                fs::write(upper.join("keep"), b"data").unwrap();
                false
            },
            |_| Ok(false),
            |_, _, _| panic!("must not unmount"),
        )
        .unwrap();
        assert!(!ok);
        assert!(ws.join("upper/keep").is_file());
        assert!(!ws.join("work").exists());
        assert!(!ws.join("merged").exists());
        fs::remove_file(ws.join("upper/keep")).unwrap();
        fs::remove_dir(ws.join("upper")).unwrap();

        // Successful mount writes marker only when mountpoint is verified live.
        let ok = try_mount_overlay_with(
            &ws,
            &base,
            LazyOverlayKind::Kernel,
            |_, _, _, _| true,
            |_| Ok(true),
            |_, _, _| panic!("must not unmount"),
        )
        .unwrap();
        assert!(ok);
        assert!(ws.join(KERNEL_OVERLAY_MARKER).is_file());
        assert_eq!(
            lazy_overlay_kind(&ws).unwrap(),
            Some(LazyOverlayKind::Kernel)
        );

        fs::remove_dir_all(root).unwrap();
    }
}
