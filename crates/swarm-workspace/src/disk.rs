//! Volume free-space inspection, disk budgets, and ordered LRU eviction.
//!
//! Uses POSIX `df -Pk` rather than ABI-fragile `statvfs` FFI so macOS APFS
//! available space (conservative, excluding purgeable snapshots) and Linux
//! filesystems work uniformly with zero external dependencies.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// One gibibyte in bytes.
pub const GIB: u64 = 1024 * 1024 * 1024;

/// Default age after which cached gate verdicts are considered stale during
/// disk eviction (7 days).
const STALE_CACHE_AGE: Duration = Duration::from_secs(7 * 24 * 3600);

/// Default age after which leftover temporary directories/files are considered
/// stale during disk eviction (1 hour).
const STALE_TEMP_AGE: Duration = Duration::from_secs(3600);

/// Total and available space on the volume hosting a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VolumeSpace {
    pub total_bytes: u64,
    pub free_bytes: u64,
}

/// Disk-space governance thresholds for a slot pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiskBudget {
    /// Hard minimum free bytes that must remain on the host volume.
    pub floor_bytes: u64,
    /// Soft cap on total managed bytes under the slots root (`0` = unlimited).
    pub max_total_bytes: u64,
    /// Maximum number of slots allowed to hold heavy build directories (`derived/`).
    pub max_build_slots: usize,
}

impl Default for DiskBudget {
    fn default() -> Self {
        Self {
            floor_bytes: 8 * GIB,
            max_total_bytes: 24 * GIB,
            max_build_slots: 1,
        }
    }
}

impl DiskBudget {
    /// Construct a budget from GiB floating-point values.
    pub fn from_gb(floor_gb: f64, max_total_gb: f64, max_build_slots: usize) -> Self {
        let to_bytes = |gb: f64| -> u64 {
            if !gb.is_finite() || gb <= 0.0 {
                0
            } else {
                (gb * (GIB as f64)).round() as u64
            }
        };
        Self {
            floor_bytes: to_bytes(floor_gb),
            max_total_bytes: to_bytes(max_total_gb),
            max_build_slots: max_build_slots.max(1),
        }
    }
}

/// Summary of space reclaimed by [`evict_to_floor`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EvictionReport {
    pub freed_bytes: u64,
    pub removed_cache_entries: usize,
    pub removed_derived_dirs: Vec<PathBuf>,
    pub removed_slots: Vec<PathBuf>,
    pub free_bytes_after: u64,
}

/// Query total and available bytes on the volume containing `path` using `df -Pk`.
pub fn volume_space(path: &Path) -> io::Result<VolumeSpace> {
    let target = existing_ancestor(path);
    let output = Command::new("df").args(["-Pk"]).arg(&target).output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "df -Pk {} failed ({}): {}",
            target.display(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let stdout = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    parse_df_pk_output(&stdout)
}

/// Return conservative available bytes on the volume containing `path` via `df -Pk`.
pub fn volume_free_bytes(path: &Path) -> io::Result<u64> {
    Ok(volume_space(path)?.free_bytes)
}

/// Return total capacity in bytes of the volume containing `path` via `df -Pk`.
pub fn volume_total_bytes(path: &Path) -> io::Result<u64> {
    Ok(volume_space(path)?.total_bytes)
}

/// Parse POSIX `df -Pk` output into [`VolumeSpace`].
///
/// Handles spaces in both the filesystem column and the mount-point column by
/// anchoring on the `<N>%` capacity column.
pub fn parse_df_pk_output(stdout: &str) -> io::Result<VolumeSpace> {
    let data_line = stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .skip(1)
        .last()
        .ok_or_else(|| io::Error::other("df -Pk returned no data row"))?;

    let tokens: Vec<&str> = data_line.split_whitespace().collect();
    let pct_idx = tokens
        .iter()
        .enumerate()
        .find_map(|(i, tok)| {
            let num = tok.strip_suffix('%')?;
            (i >= 3 && !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())).then_some(i)
        })
        .ok_or_else(|| {
            io::Error::other(format!(
                "unexpected df -Pk row format (missing capacity%): {data_line}"
            ))
        })?;

    let total_kib: u64 = tokens[pct_idx - 3].parse().map_err(|_| {
        io::Error::other(format!(
            "invalid df -Pk 1024-blocks value: {}",
            tokens[pct_idx - 3]
        ))
    })?;
    // POSIX df can report negative availability when reserved blocks are in use.
    let available = tokens[pct_idx - 1];
    let avail_kib = available
        .parse::<i128>()
        .ok()
        .and_then(|blocks| u64::try_from(blocks.max(0)).ok())
        .ok_or_else(|| io::Error::other(format!("invalid df -Pk available value: {available}")))?;

    Ok(VolumeSpace {
        total_bytes: total_kib.saturating_mul(1024),
        free_bytes: avail_kib.saturating_mul(1024),
    })
}

/// Detailed on-disk space breakdown separating private (exclusive) bytes from
/// shared Copy-on-Write / hard-linked extents.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DiskUsageBreakdown {
    pub logical_bytes: u64,
    pub allocated_bytes: u64,
    pub exclusive_bytes: u64,
    pub shared_cow_bytes: u64,
}

impl DiskUsageBreakdown {
    fn add(&mut self, other: Self) {
        self.logical_bytes = self.logical_bytes.saturating_add(other.logical_bytes);
        self.allocated_bytes = self.allocated_bytes.saturating_add(other.allocated_bytes);
        self.exclusive_bytes = self.exclusive_bytes.saturating_add(other.exclusive_bytes);
        self.shared_cow_bytes = self.shared_cow_bytes.saturating_add(other.shared_cow_bytes);
    }
}

/// Recursively compute logical, allocated, exclusive, and shared CoW byte
/// usage under `path`. Never follows symbolic links.
pub fn dir_disk_usage(path: &Path) -> io::Result<DiskUsageBreakdown> {
    let mut seen_inodes = std::collections::BTreeSet::<(u64, u64)>::new();
    dir_disk_usage_inner(path, &mut seen_inodes)
}

/// Return exclusive (private, unshared) bytes under `path`.
pub fn dir_exclusive_bytes(path: &Path) -> io::Result<u64> {
    Ok(dir_disk_usage(path)?.exclusive_bytes)
}

fn dir_disk_usage_inner(
    path: &Path,
    seen_inodes: &mut std::collections::BTreeSet<(u64, u64)>,
) -> io::Result<DiskUsageBreakdown> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(DiskUsageBreakdown::default()),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        return Ok(file_disk_usage(path, &meta, seen_inodes));
    }
    let mut total = DiskUsageBreakdown::default();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let entry_path = entry.path();
            let meta = match fs::symlink_metadata(&entry_path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if meta.is_dir() {
                stack.push(entry_path);
            } else {
                total.add(file_disk_usage(&entry_path, &meta, seen_inodes));
            }
        }
    }
    Ok(total)
}

fn file_disk_usage(
    path: &Path,
    meta: &fs::Metadata,
    seen_inodes: &mut std::collections::BTreeSet<(u64, u64)>,
) -> DiskUsageBreakdown {
    let logical_bytes = meta.len();
    #[cfg(unix)]
    let allocated_bytes = {
        use std::os::unix::fs::MetadataExt;
        meta.blocks().saturating_mul(512)
    };
    #[cfg(not(unix))]
    let allocated_bytes = logical_bytes;

    if !meta.is_file() {
        return DiskUsageBreakdown {
            logical_bytes,
            allocated_bytes,
            exclusive_bytes: allocated_bytes,
            shared_cow_bytes: 0,
        };
    }

    #[cfg(target_os = "macos")]
    {
        let _ = seen_inodes;
        if let Some((private_size, clone_refcnt)) = macos_apfs_private_and_refcnt(path) {
            let exclusive = if clone_refcnt > 1 || private_size < allocated_bytes {
                private_size.min(allocated_bytes)
            } else {
                allocated_bytes
            };
            let shared = allocated_bytes.saturating_sub(exclusive);
            return DiskUsageBreakdown {
                logical_bytes,
                allocated_bytes,
                exclusive_bytes: exclusive,
                shared_cow_bytes: shared,
            };
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let first_seen = seen_inodes.insert((meta.dev(), meta.ino()));
        if !first_seen || meta.nlink() > 1 {
            return DiskUsageBreakdown {
                logical_bytes,
                allocated_bytes,
                exclusive_bytes: 0,
                shared_cow_bytes: allocated_bytes,
            };
        }
    }

    let _ = path;
    DiskUsageBreakdown {
        logical_bytes,
        allocated_bytes,
        exclusive_bytes: allocated_bytes,
        shared_cow_bytes: 0,
    }
}

#[cfg(target_os = "macos")]
fn macos_apfs_private_and_refcnt(path: &Path) -> Option<(u64, i32)> {
    use std::ffi::{c_char, c_int, c_uint, c_void, CString};
    use std::os::unix::ffi::OsStrExt;

    const ATTR_BIT_MAP_COUNT: u16 = 5;
    const ATTR_CMN_RETURNED_ATTRS: u32 = 0x8000_0000;
    const ATTR_CMNEXT_PRIVATESIZE: u32 = 0x0000_0008;
    const ATTR_CMNEXT_CLONE_REFCNT: u32 = 0x0000_1000;
    const FSOPT_NOFOLLOW: c_uint = 0x0000_0001;
    const FSOPT_ATTR_CMN_EXTENDED: c_uint = 0x0000_0020;

    #[repr(C)]
    struct AttrList {
        bitmapcount: u16,
        reserved: u16,
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }

    #[repr(C)]
    struct AttributeSet {
        commonattr: u32,
        volattr: u32,
        dirattr: u32,
        fileattr: u32,
        forkattr: u32,
    }

    #[repr(C, packed)]
    struct AttrBuf {
        length: u32,
        returned: AttributeSet,
        private_size: i64,
        clone_refcnt: i32,
    }

    extern "C" {
        fn getattrlist(
            path: *const c_char,
            attr_list: *mut AttrList,
            attr_buf: *mut c_void,
            attr_buf_size: usize,
            options: c_uint,
        ) -> c_int;
    }

    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut al = AttrList {
        bitmapcount: ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTR_CMN_RETURNED_ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: ATTR_CMNEXT_PRIVATESIZE | ATTR_CMNEXT_CLONE_REFCNT,
    };
    let mut buf = AttrBuf {
        length: 0,
        returned: AttributeSet {
            commonattr: 0,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        },
        private_size: 0,
        clone_refcnt: 1,
    };
    let rc = unsafe {
        getattrlist(
            c_path.as_ptr(),
            &mut al,
            (&mut buf as *mut AttrBuf).cast::<c_void>(),
            std::mem::size_of::<AttrBuf>(),
            FSOPT_ATTR_CMN_EXTENDED | FSOPT_NOFOLLOW,
        )
    };
    if rc != 0 {
        return None;
    }
    let fork_ret = buf.returned.forkattr;
    if (fork_ret & ATTR_CMNEXT_PRIVATESIZE) == 0 {
        return None;
    }
    let priv_size = buf.private_size.max(0) as u64;
    let refcnt = if (fork_ret & ATTR_CMNEXT_CLONE_REFCNT) != 0 {
        buf.clone_refcnt
    } else {
        1
    };
    Some((priv_size, refcnt))
}

/// Recursively sum logical file sizes under `path`, ignoring entries that
/// disappear concurrently. Returns `0` if `path` does not exist.
pub fn dir_size_bytes(path: &Path) -> io::Result<u64> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(e),
    };
    if !meta.is_dir() {
        return Ok(meta.len());
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            let entry_path = entry.path();
            let meta = match fs::symlink_metadata(&entry_path) {
                Ok(m) => m,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if meta.is_dir() {
                stack.push(entry_path);
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Ok(total)
}

/// Enforce `budget` by running the ordered LRU eviction ladder until volume
/// free space is at least `budget.floor_bytes` and managed space under
/// `slots_root` is within `budget.max_total_bytes`.
///
/// Eviction order:
/// 1. Stale cache entries (`gate-verdicts` older than 7 days) and stale `.tmp*`
///    artifacts under `cache_root` and `slots_root/<current_repo_id>`.
/// 2. Idle worker `derived/` directories in `current_repo_id` (LRU order).
/// 3. Idle worker slot directories in other repos under `slots_root` (LRU order).
/// 4. Idle gate `derived/` directories in other repos under `slots_root` (LRU order).
/// 5. Hard brake: returns `Err` if volume free space is still below `budget.floor_bytes`.
pub fn evict_to_floor(
    slots_root: &Path,
    current_repo_id: &str,
    cache_root: Option<&Path>,
    budget: DiskBudget,
) -> io::Result<EvictionReport> {
    evict_to_floor_with_probe(slots_root, current_repo_id, cache_root, budget, |p| {
        volume_free_bytes(p)
    })
}

/// Same as [`evict_to_floor`], accepting a custom volume free-space probe for
/// deterministic testing.
pub fn evict_to_floor_with_probe<F>(
    slots_root: &Path,
    current_repo_id: &str,
    cache_root: Option<&Path>,
    budget: DiskBudget,
    mut free_probe: F,
) -> io::Result<EvictionReport>
where
    F: FnMut(&Path) -> io::Result<u64>,
{
    let mut report = EvictionReport::default();
    let probe_path = existing_ancestor(slots_root);

    let check_satisfied = |free: u64, managed: u64| -> bool {
        free >= budget.floor_bytes
            && (budget.max_total_bytes == 0 || managed <= budget.max_total_bytes)
    };

    let mut free = free_probe(&probe_path)?;
    let mut managed = if budget.max_total_bytes > 0 {
        dir_exclusive_bytes(slots_root)?
    } else {
        0
    };
    if check_satisfied(free, managed) {
        report.free_bytes_after = free;
        return Ok(report);
    }

    // Rung 1: stale cache entries (>7d) and stale temporary files/dirs (>1h).
    if let Some(cache_dir) = cache_root {
        let (removed_entries, freed) = prune_stale_cache(cache_dir)?;
        report.removed_cache_entries += removed_entries;
        report.freed_bytes = report.freed_bytes.saturating_add(freed);
    }
    let current_repo_dir = slots_root.join(current_repo_id);
    let (_, freed_tmp) = prune_stale_temps(&current_repo_dir)?;
    report.freed_bytes = report.freed_bytes.saturating_add(freed_tmp);

    free = free_probe(&probe_path)?;
    managed = if budget.max_total_bytes > 0 {
        dir_exclusive_bytes(slots_root)?
    } else {
        0
    };
    if check_satisfied(free, managed) {
        report.free_bytes_after = free;
        return Ok(report);
    }

    // Rung 2: idle worker `derived/` dirs in current repo (LRU first).
    let mut current_workers = list_repo_slots(&current_repo_dir, SlotFilter::WorkersOnly)?;
    current_workers.sort_by_key(|c| c.last_used_unix);
    for candidate in current_workers {
        let Some(_lock) = try_lock_slot(&candidate.slot_dir)? else {
            continue;
        };
        let derived = candidate.slot_dir.join("derived");
        if derived.exists() {
            let sz = dir_size_bytes(&derived)?;
            remove_path_best_effort(&derived)?;
            report.freed_bytes = report.freed_bytes.saturating_add(sz);
            report.removed_derived_dirs.push(derived);

            free = free_probe(&probe_path)?;
            managed = if budget.max_total_bytes > 0 {
                dir_exclusive_bytes(slots_root)?
            } else {
                0
            };
            if check_satisfied(free, managed) {
                report.free_bytes_after = free;
                return Ok(report);
            }
        }
    }

    // Rung 3: idle worker slots in OTHER repos (LRU first).
    let other_repos = list_other_repo_dirs(slots_root, current_repo_id)?;
    let mut other_workers = Vec::new();
    for repo_dir in &other_repos {
        other_workers.extend(list_repo_slots(repo_dir, SlotFilter::WorkersOnly)?);
    }
    other_workers.sort_by_key(|c| c.last_used_unix);
    for candidate in other_workers {
        let Some(lock) = try_lock_slot(&candidate.slot_dir)? else {
            continue;
        };
        let sz = dir_size_bytes(&candidate.slot_dir)?;
        // Keep the lock held while removing the directory contents, then drop
        // the fd and remove the directory itself.
        let remove_result = remove_slot_dir_locked(&candidate.slot_dir, lock);
        if remove_result.is_ok() {
            report.freed_bytes = report.freed_bytes.saturating_add(sz);
            report.removed_slots.push(candidate.slot_dir);

            free = free_probe(&probe_path)?;
            managed = if budget.max_total_bytes > 0 {
                dir_exclusive_bytes(slots_root)?
            } else {
                0
            };
            if check_satisfied(free, managed) {
                report.free_bytes_after = free;
                return Ok(report);
            }
        }
    }

    // Rung 4: idle gate `derived/` dirs in OTHER repos (LRU first).
    let mut other_gates = Vec::new();
    for repo_dir in &other_repos {
        other_gates.extend(list_repo_slots(repo_dir, SlotFilter::GatesOnly)?);
    }
    other_gates.sort_by_key(|c| c.last_used_unix);
    for candidate in other_gates {
        let Some(_lock) = try_lock_slot(&candidate.slot_dir)? else {
            continue;
        };
        let derived = candidate.slot_dir.join("derived");
        if derived.exists() {
            let sz = dir_size_bytes(&derived)?;
            remove_path_best_effort(&derived)?;
            report.freed_bytes = report.freed_bytes.saturating_add(sz);
            report.removed_derived_dirs.push(derived);

            free = free_probe(&probe_path)?;
            managed = if budget.max_total_bytes > 0 {
                dir_exclusive_bytes(slots_root)?
            } else {
                0
            };
            if check_satisfied(free, managed) {
                report.free_bytes_after = free;
                return Ok(report);
            }
        }
    }

    // Rung 5: hard brake if still below volume floor.
    free = free_probe(&probe_path)?;
    report.free_bytes_after = free;
    if free < budget.floor_bytes {
        let free_gb = free as f64 / GIB as f64;
        let floor_gb = budget.floor_bytes as f64 / GIB as f64;
        return Err(io::Error::other(format!(
            "disk space below hard floor after eviction: {free_gb:.2} GiB free < {floor_gb:.2} GiB floor (freed {:.2} MiB); run `swarm slots prune --all` to reclaim space",
            report.freed_bytes as f64 / (1024.0 * 1024.0)
        )));
    }

    Ok(report)
}

#[derive(Clone, Copy)]
enum SlotFilter {
    WorkersOnly,
    GatesOnly,
}

struct SlotCandidate {
    slot_dir: PathBuf,
    last_used_unix: u64,
}

fn list_other_repo_dirs(slots_root: &Path, current_repo_id: &str) -> io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(slots_root) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.starts_with('.') || name == current_repo_id {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            out.push(path);
        }
    }
    Ok(out)
}

fn list_repo_slots(repo_dir: &Path, filter: SlotFilter) -> io::Result<Vec<SlotCandidate>> {
    let entries = match fs::read_dir(repo_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in entries {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        let matches = match filter {
            SlotFilter::WorkersOnly => name.starts_with("worker-"),
            SlotFilter::GatesOnly => name == "gate" || name.starts_with("gate-"),
        };
        if !matches {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
            out.push(SlotCandidate {
                last_used_unix: read_slot_last_used_unix(&path),
                slot_dir: path,
            });
        }
    }
    Ok(out)
}

fn read_slot_last_used_unix(slot_dir: &Path) -> u64 {
    let meta_path = slot_dir.join("meta.tsv");
    if let Ok(text) = fs::read_to_string(&meta_path) {
        for line in text.lines() {
            if let Some(val) = line.strip_prefix("last_used_unix\t") {
                if let Ok(ts) = val.trim().parse::<u64>() {
                    return ts;
                }
            }
        }
    }
    fs::metadata(slot_dir)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs())
}

fn prune_stale_cache(cache_root: &Path) -> io::Result<(usize, u64)> {
    let mut removed = 0usize;
    let mut freed = 0u64;

    let (tmp_count, tmp_freed) = prune_stale_temps(cache_root)?;
    removed += tmp_count;
    freed = freed.saturating_add(tmp_freed);

    // Prune stale gate-verdict entries older than 7 days.
    let verdicts_entries = cache_root.join("gate-verdicts").join("entries");
    if let Ok(rd) = fs::read_dir(&verdicts_entries) {
        let now = SystemTime::now();
        for entry in rd {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            let max_age = match ext {
                Some("tsv") => STALE_CACHE_AGE,
                Some("tmp") => STALE_TEMP_AGE,
                _ => continue,
            };
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            let stale = meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .is_some_and(|age| age > max_age);
            if stale {
                let sz = meta.len();
                if fs::remove_file(&path).is_ok() {
                    removed += 1;
                    freed = freed.saturating_add(sz);
                }
            }
        }
    }

    Ok((removed, freed))
}

fn prune_stale_temps(dir: &Path) -> io::Result<(usize, u64)> {
    let rd = match fs::read_dir(dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(e) => return Err(e),
    };
    let now = SystemTime::now();
    let mut removed = 0usize;
    let mut freed = 0u64;
    for entry in rd {
        let Ok(entry) = entry else { continue };
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !(name.starts_with(".tmp-") || name.ends_with(".tmp")) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        let stale = meta
            .modified()
            .ok()
            .and_then(|m| now.duration_since(m).ok())
            .is_some_and(|age| age > STALE_TEMP_AGE);
        if stale {
            let sz = dir_size_bytes(&path).unwrap_or(0);
            if remove_path_best_effort(&path).is_ok() {
                removed += 1;
                freed = freed.saturating_add(sz);
            }
        }
    }
    Ok((removed, freed))
}

fn remove_path_best_effort(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let res = if meta.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };
    match res {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn remove_slot_dir_locked(slot_dir: &Path, lock: FlockGuard) -> io::Result<()> {
    if let Ok(rd) = fs::read_dir(slot_dir) {
        for entry in rd.flatten() {
            if entry.file_name() == ".lock" {
                continue;
            }
            let _ = remove_path_best_effort(&entry.path());
        }
    }
    let _ = fs::remove_file(slot_dir.join(".lock"));
    drop(lock);
    remove_path_best_effort(slot_dir)
}

pub(crate) fn existing_ancestor(path: &Path) -> PathBuf {
    for ancestor in path.ancestors() {
        if !ancestor.as_os_str().is_empty() && ancestor.exists() {
            return ancestor.to_path_buf();
        }
    }
    PathBuf::from("/")
}

/// RAII wrapper around an `flock(LOCK_EX)` file handle.
///
/// Explicitly calls `flock(fd, LOCK_UN)` in `Drop` so releasing a lease in a
/// multi-threaded process takes effect immediately even if another thread is
/// transiently between `fork()` and `execve()` (when `O_CLOEXEC` has not yet
/// closed the duplicated fd). If the process dies via `SIGKILL`, the OS kernel
/// still releases the lock automatically when the process terminates.
#[derive(Debug)]
pub struct FlockGuard(File);

impl FlockGuard {
    pub(crate) fn new(file: File) -> Self {
        Self(file)
    }
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        let _ = flock_unlock(&self.0);
    }
}

/// Acquire a non-blocking exclusive `flock` on `<slot_dir>/.lock`.
/// Returns `Ok(None)` if the slot is currently locked by another holder.
pub fn try_lock_slot(slot_dir: &Path) -> io::Result<Option<FlockGuard>> {
    Ok(lock_slot_file(&slot_dir.join(".lock"), false, || {})?.map(FlockGuard::new))
}

/// How many times `lock_slot_file` opens and locks `.lock` again when the file
/// it locked was unlinked or replaced before the lock was granted.
const SLOT_LOCK_ATTEMPTS: usize = 5;

/// Opens `lock_path` (creating it), takes an exclusive `flock` on it, and
/// returns the file only if the locked descriptor is still the file at
/// `lock_path`. Slot removal deletes `.lock` while holding its `flock`, so a
/// process that opened the file just before the removal can be granted a lock
/// on an unlinked inode; that lock is dropped and the open-and-lock is retried.
/// With `blocking`, waits for the holder (calling `on_wait` before each wait);
/// otherwise returns `Ok(None)` when another holder has the lock.
pub(crate) fn lock_slot_file(
    lock_path: &Path,
    blocking: bool,
    mut on_wait: impl FnMut(),
) -> io::Result<Option<File>> {
    for _ in 0..SLOT_LOCK_ATTEMPTS {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(lock_path)?;
        if !try_flock_exclusive(&file)? {
            if !blocking {
                return Ok(None);
            }
            on_wait();
            flock_exclusive(&file)?;
        }
        if slot_lock_is_current(&file, lock_path)? {
            return Ok(Some(file));
        }
        // Dropping `file` releases the lock on the unlinked or replaced inode.
    }
    Err(io::Error::other(format!(
        "slot lock {} was removed or replaced {SLOT_LOCK_ATTEMPTS} times while it was being locked; retry",
        lock_path.display()
    )))
}

/// Whether the open descriptor `file` is the file currently at `lock_path`,
/// compared by device and inode. A missing path, or one that names another
/// file (including a symlink), is not current.
pub(crate) fn slot_lock_is_current(file: &File, lock_path: &Path) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let held = file.metadata()?;
    match fs::symlink_metadata(lock_path) {
        Ok(at_path) => Ok(at_path.dev() == held.dev() && at_path.ino() == held.ino()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Non-blocking `flock(fd, LOCK_EX | LOCK_NB)`. Returns `Ok(true)` if acquired,
/// `Ok(false)` if held by another open file description.
#[cfg(unix)]
pub fn try_flock_exclusive(file: &File) -> io::Result<bool> {
    try_flock(file, 2) // LOCK_EX
}

/// Read-only liveness probe. Shared readers never contend with one another.
/// Opens `.lock` read-only and never creates it: a missing `.lock` reports
/// `false` (not locked), and a held exclusive lock reports `true`.
#[cfg(unix)]
pub fn slot_is_locked(dir: &Path) -> bool {
    const LOCK_SH: i32 = 1;
    File::open(dir.join(".lock"))
        .and_then(|file| try_flock(&file, LOCK_SH))
        .is_ok_and(|acquired| !acquired)
}

#[cfg(not(unix))]
pub fn slot_is_locked(_: &Path) -> bool {
    false
}

#[cfg(unix)]
fn try_flock(file: &File, mode: i32) -> io::Result<bool> {
    use std::os::unix::io::AsRawFd;

    const LOCK_NB: i32 = 4;

    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }

    loop {
        // SAFETY: `file.as_raw_fd()` is a live open file descriptor owned by `file`.
        let rc = unsafe { flock(file.as_raw_fd(), mode | LOCK_NB) };
        if rc == 0 {
            return Ok(true);
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if err.kind() == io::ErrorKind::WouldBlock {
            return Ok(false);
        }
        return Err(err);
    }
}

#[cfg(not(unix))]
pub fn try_flock_exclusive(_file: &File) -> io::Result<bool> {
    Ok(true)
}

/// Blocking `flock(fd, LOCK_EX)`.
#[cfg(unix)]
pub(crate) fn flock_exclusive(file: &File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    const LOCK_EX: i32 = 2;

    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }

    loop {
        // SAFETY: `file.as_raw_fd()` is a live open file descriptor owned by `file`.
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

#[cfg(not(unix))]
pub(crate) fn flock_exclusive(_file: &File) -> io::Result<()> {
    Ok(())
}

/// Explicit `flock(fd, LOCK_UN)`.
#[cfg(unix)]
pub(crate) fn flock_unlock(file: &File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    const LOCK_UN: i32 = 8;

    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }

    loop {
        // SAFETY: `file.as_raw_fd()` is a live open file descriptor owned by `file`.
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_UN) };
        if rc == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return Err(err);
    }
}

#[cfg(not(unix))]
pub(crate) fn flock_unlock(_file: &File) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "swarm-disk-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn slot_lock_helper_rejects_a_descriptor_whose_path_was_replaced() {
        let dir = TempDir::new("stale-slot-lock");
        let lock_path = dir.0.join(".lock");

        // A holder locks the file it opened, then the slot's `.lock` is
        // unlinked and recreated, as a removal followed by a new slot would do.
        let stale = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        assert!(try_flock_exclusive(&stale).unwrap());
        fs::remove_file(&lock_path).unwrap();
        fs::write(&lock_path, "").unwrap();
        assert!(
            !slot_lock_is_current(&stale, &lock_path).unwrap(),
            "a descriptor on the unlinked .lock must not count as a valid hold"
        );

        // With the path gone entirely, nothing is current either.
        fs::remove_file(&lock_path).unwrap();
        assert!(!slot_lock_is_current(&stale, &lock_path).unwrap());
        drop(stale);

        // A normal acquisition still works: the helper grants a lock on the
        // file at the path, and that descriptor is current.
        let fresh = lock_slot_file(&lock_path, false, || {})
            .unwrap()
            .expect("the slot lock is free");
        assert!(slot_lock_is_current(&fresh, &lock_path).unwrap());
        // Release through FlockGuard, which unlocks explicitly: a forked child
        // of another test thread can briefly hold a copy of the descriptor.
        let guard = FlockGuard::new(fresh);
        assert!(
            try_lock_slot(&dir.0).unwrap().is_none(),
            "a second holder must be refused while the first holds the lock"
        );
        drop(guard);
        assert!(try_lock_slot(&dir.0).unwrap().is_some());
    }

    fn write_sized(path: &Path, bytes: usize) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(path, vec![b'x'; bytes]).unwrap();
    }

    fn make_slot(
        repo_dir: &Path,
        name: &str,
        last_used_unix: u64,
        derived_bytes: usize,
    ) -> PathBuf {
        let slot = repo_dir.join(name);
        fs::create_dir_all(slot.join("tree")).unwrap();
        fs::write(slot.join("tree/src.txt"), "hello").unwrap();
        fs::write(
            slot.join("meta.tsv"),
            format!("last_used_unix\t{last_used_unix}\n"),
        )
        .unwrap();
        if derived_bytes > 0 {
            write_sized(&slot.join("derived/build.bin"), derived_bytes);
        }
        slot
    }

    #[test]
    fn parses_macos_and_linux_df_pk_output() {
        let mac = "\
Filesystem   1024-blocks      Used Available Capacity  Mounted on
/dev/disk3s5   482797652 389071864  39110476    91%    /System/Volumes/Data
";
        let sp = parse_df_pk_output(mac).unwrap();
        assert_eq!(sp.total_bytes, 482_797_652 * 1024);
        assert_eq!(sp.free_bytes, 39_110_476 * 1024);

        let spaced = "\
Filesystem      1024-blocks      Used Available Capacity  Mounted on
map auto home      1000000    250000    750000      25%   /Volumes/Macintosh HD
";
        let sp2 = parse_df_pk_output(spaced).unwrap();
        assert_eq!(sp2.total_bytes, 1_000_000 * 1024);
        assert_eq!(sp2.free_bytes, 750_000 * 1024);
        assert!(parse_df_pk_output("garbage").is_err());
    }

    #[test]
    fn df_reports_no_free_bytes_when_usage_reaches_reserved_blocks() {
        for row in [
            "volume 100000 95500 0 100% /",
            "volume 100000 96000 -500 101% /",
        ] {
            let output =
                format!("Filesystem 1024-blocks Used Available Capacity Mounted on\n{row}\n");
            let space = parse_df_pk_output(&output).unwrap();
            assert_eq!(space.total_bytes, 100_000 * 1024);
            assert_eq!(space.free_bytes, 0);
        }
    }

    #[test]
    fn volume_free_bytes_works_on_existing_and_nonexistent_paths() {
        let dir = TempDir::new("df-live");
        let free = volume_free_bytes(&dir.0).unwrap();
        assert!(free > 0);
        let free_missing = volume_free_bytes(&dir.0.join("does/not/exist/yet")).unwrap();
        assert!(free_missing > 0);
    }

    #[test]
    fn eviction_ladder_follows_order_respects_flock_and_stops_at_floor() {
        let tmp = TempDir::new("evict-ladder");
        let slots_root = tmp.0.join("slots");
        let cache_root = tmp.0.join("cache/cur");
        let cur_repo = slots_root.join("cur");
        let other_repo = slots_root.join("other");

        // Rung 1: stale cache entry (>7d old).
        let stale_entry = cache_root.join("gate-verdicts/entries/old.tsv");
        write_sized(&stale_entry, 4096);
        // Backdate mtime by 10 days using crate::times.
        let ten_days_ago = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
            - 10 * 86400;
        set_mtime_secs(&stale_entry, ten_days_ago);

        // Rung 2: current repo workers — worker-1 is active (locked), worker-2 (older) and worker-3 (newer) are idle.
        let w1 = make_slot(&cur_repo, "worker-1", 10, 8192);
        let _active_lock = try_lock_slot(&w1).unwrap().expect("lock worker-1");
        let w2 = make_slot(&cur_repo, "worker-2", 20, 8192);
        let w3 = make_slot(&cur_repo, "worker-3", 30, 8192);

        // Rung 3: other repo idle worker slot.
        let ow1 = make_slot(&other_repo, "worker-1", 15, 8192);

        // Rung 4: other repo idle gate derived/.
        let og = make_slot(&other_repo, "gate", 12, 8192);

        // Simulate free bytes starting at 1000 and rising by whatever was actually deleted
        // from disk relative to initial size.
        let initial_disk = dir_size_bytes(&tmp.0).unwrap();
        let budget = DiskBudget {
            floor_bytes: 28_000,
            max_total_bytes: 0,
            max_build_slots: 1,
        };

        let report =
            evict_to_floor_with_probe(&slots_root, "cur", Some(&cache_root), budget, |_p| {
                let current_disk = dir_size_bytes(&tmp.0)?;
                let reclaimed = initial_disk.saturating_sub(current_disk);
                Ok(1000 + reclaimed)
            })
            .unwrap();

        // Active worker-1 derived/ MUST remain untouched!
        assert!(w1.join("derived/build.bin").exists());
        // Stale cache removed (Rung 1).
        assert!(!stale_entry.exists());
        assert_eq!(report.removed_cache_entries, 1);
        // Current repo idle worker-2 & worker-3 derived/ removed (Rung 2), trees preserved!
        assert!(!w2.join("derived").exists());
        assert!(w2.join("tree/src.txt").exists());
        assert!(!w3.join("derived").exists());
        assert!(w3.join("tree/src.txt").exists());
        // Other repo worker-1 removed (Rung 3) -> reaches floor (1000 + 4096 + 8192 + 8192 + ~8200 > 28000).
        assert!(!ow1.exists());
        // Other repo gate derived/ should NOT have been needed!
        assert!(og.join("derived/build.bin").exists());
        assert!(report.free_bytes_after >= budget.floor_bytes);
    }

    #[test]
    fn eviction_hard_brake_returns_error_when_still_below_floor() {
        let tmp = TempDir::new("evict-brake");
        let slots_root = tmp.0.join("slots");
        let other_repo = slots_root.join("other");
        let og = make_slot(&other_repo, "gate", 5, 4096);

        let budget = DiskBudget {
            floor_bytes: 8 * GIB,
            max_total_bytes: 0,
            max_build_slots: 1,
        };
        let err =
            evict_to_floor_with_probe(&slots_root, "cur", None, budget, |_| Ok(1024)).unwrap_err();
        assert!(err.to_string().contains("below hard floor"), "{err}");
        // Even before hard-braking, it did try rung 4 (other repo gate derived/).
        assert!(!og.join("derived").exists());
        assert!(og.join("tree/src.txt").exists());
    }

    fn set_mtime_secs(path: &Path, secs: u64) {
        let file = OpenOptions::new().write(true).open(path).unwrap();
        let ts = UNIX_EPOCH + Duration::from_secs(secs);
        file.set_times(fs::FileTimes::new().set_modified(ts))
            .unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apfs_cow_accounting_separates_exclusive_and_shared_bytes() {
        use std::io::{Seek, Write};
        let tmp = TempDir::new("apfs-cow-acct");
        let src_dir = tmp.0.join("src");
        let clone_dir = tmp.0.join("clone");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&clone_dir).unwrap();
        let src_file = src_dir.join("blob.bin");
        let clone_file = clone_dir.join("blob.bin");
        fs::write(&src_file, vec![b'a'; 2 * 1024 * 1024]).unwrap();

        if crate::clonefile_raw(&src_file, &clone_file).is_err() {
            // Non-APFS filesystem in test env: verify breakdown still succeeds.
            let u = dir_disk_usage(&src_dir).unwrap();
            assert!(u.logical_bytes >= 2 * 1024 * 1024);
            return;
        }

        let cloned_usage = dir_disk_usage(&clone_dir).unwrap();
        assert_eq!(cloned_usage.logical_bytes, 2 * 1024 * 1024);
        assert!(
            cloned_usage.shared_cow_bytes > 0,
            "expected shared CoW bytes after clonefile: {cloned_usage:?}"
        );
        assert_eq!(
            cloned_usage.exclusive_bytes, 0,
            "expected zero exclusive bytes right after clonefile: {cloned_usage:?}"
        );

        // Mutate the first 64 KiB of the cloned file and confirm exclusive usage rises.
        let mut f = OpenOptions::new().write(true).open(&clone_file).unwrap();
        f.seek(std::io::SeekFrom::Start(0)).unwrap();
        f.write_all(&vec![b'b'; 64 * 1024]).unwrap();
        f.sync_all().unwrap();
        drop(f);

        let dirty_usage = dir_disk_usage(&clone_dir).unwrap();
        assert!(
            dirty_usage.exclusive_bytes >= 64 * 1024,
            "expected exclusive bytes >= 64 KiB after overwrite: {dirty_usage:?}"
        );
        assert!(
            dirty_usage.shared_cow_bytes > 0,
            "expected remaining extents to stay shared CoW: {dirty_usage:?}"
        );
    }
}
