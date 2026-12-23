//! Fixed-path persistent warm slots backed by OS-reclaimed `flock(2)` leases.
//!
//! Layout under `<slots_base_root>/<repo-id>/` (canonicalized once so Xcode
//! `DerivedData` and Cargo incremental paths never drift across runs):
//! ```text
//! <slots_base_root>/<repo-id>/
//!   gate/                 # primary fixed-path gate slot (shared by fast + full)
//!     .lock               # flock(LOCK_EX) OS-reclaimed lease
//!     meta.tsv            # head_sha, built_sha, build_dirty, last_used_unix
//!     tree/               # the checkout; its `.git` is rebuilt for each lease
//!     coord.git/          # the coordinator's Git directory for tree/
//!     derived/            # sibling OUTSIDE tree/ -> immune to `git clean`
//!   worker-1/ .. worker-N/
//!     .lock
//!     meta.tsv
//!     tree/
//!     coord.git/
//!     derived/            # only created when slot is build-enabled
//! ```
//!
//! Whoever uses a slot (a worker, or test code the gate runs) can write
//! anywhere inside `tree/`, including `tree/.git`. The coordinator therefore
//! never runs Git with `tree/.git` as the repository: every Git process of
//! this module is started with `--git-dir=<slot>/coord.git
//! --work-tree=<slot>/tree`. `coord.git` is created anew for every lease, so
//! no configuration, hook, attribute, exclude rule or ref survives from one
//! lease to the next; only its index is carried over. The index holds the
//! stat cache of the files in `tree/`, which is what lets the next lease
//! find the files a tenant changed without hashing every tracked file again.
//! `tree/.git` is written from `coord.git` at the start of a lease, for the
//! tenant's own use, and is never read as a repository afterwards.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::disk::{
    dir_disk_usage, dir_exclusive_bytes, dir_size_bytes, evict_to_floor, lock_slot_file,
    slot_is_locked, try_lock_slot, volume_free_bytes, DiskBudget, EvictionReport, FlockGuard, GIB,
};
use crate::{absolute_root, clone_tree_apfs, copy_tree_recursive, Strategy};

/// Identifies a fixed-path slot within a repository's [`SlotPool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SlotKind {
    /// Primary or secondary gate slot (`Gate(1)` maps to `gate/`, `Gate(2)` to `gate-2/`).
    Gate(usize),
    /// Worker slot (`Worker(k)` maps to `worker-<k>/`).
    Worker(usize),
}

impl SlotKind {
    /// Directory name for this slot under `<slots_base_root>/<repo-id>/`.
    pub fn dir_name(self) -> String {
        match self {
            Self::Gate(0 | 1) => "gate".to_owned(),
            Self::Gate(n) => format!("gate-{n}"),
            Self::Worker(n) => format!("worker-{n}"),
        }
    }

    /// Parse a directory name back into a [`SlotKind`].
    pub fn from_dir_name(name: &str) -> Option<Self> {
        if name == "gate" {
            return Some(Self::Gate(1));
        }
        if let Some(rest) = name.strip_prefix("gate-") {
            return rest
                .parse::<usize>()
                .ok()
                .filter(|&n| n >= 2)
                .map(Self::Gate);
        }
        if let Some(rest) = name.strip_prefix("worker-") {
            return rest
                .parse::<usize>()
                .ok()
                .filter(|&n| n >= 1)
                .map(Self::Worker);
        }
        None
    }

    pub fn is_gate(self) -> bool {
        matches!(self, Self::Gate(_))
    }
}

/// Persistent metadata stored in `<slot_dir>/meta.tsv`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SlotMeta {
    pub head_sha: String,
    pub built_sha: String,
    pub build_dirty: bool,
    pub last_used_unix: u64,
}

impl SlotMeta {
    /// Read `meta.tsv` from `slot_dir`, returning defaults if missing or malformed.
    pub fn load(slot_dir: &Path) -> Self {
        let path = slot_dir.join("meta.tsv");
        let Ok(text) = fs::read_to_string(path) else {
            return Self::default();
        };
        Self::parse(&text)
    }

    /// Persist `meta.tsv` atomically inside `slot_dir`.
    pub fn save(&self, slot_dir: &Path) -> io::Result<()> {
        let target = slot_dir.join("meta.tsv");
        let tmp = slot_dir.join(format!(".meta-{}.tmp", std::process::id()));
        let result = fs::create_dir_all(slot_dir)
            .and_then(|()| fs::write(&tmp, self.encode()))
            .and_then(|()| fs::rename(&tmp, &target));
        result.map_err(|e| {
            let _ = fs::remove_file(&tmp);
            io::Error::new(e.kind(), format!("{}: {e}", target.display()))
        })
    }

    fn parse(text: &str) -> Self {
        let mut meta = Self::default();
        for line in text.lines() {
            let Some((k, v)) = line.split_once('\t') else {
                continue;
            };
            match k {
                "head_sha" => meta.head_sha = v.trim().to_owned(),
                "built_sha" => meta.built_sha = v.trim().to_owned(),
                "build_dirty" => meta.build_dirty = v.trim() == "true",
                "last_used_unix" => {
                    if let Ok(ts) = v.trim().parse::<u64>() {
                        meta.last_used_unix = ts;
                    }
                }
                _ => {}
            }
        }
        meta
    }

    fn encode(&self) -> String {
        format!(
            "head_sha\t{}\nbuilt_sha\t{}\nbuild_dirty\t{}\nlast_used_unix\t{}\n",
            self.head_sha, self.built_sha, self.build_dirty, self.last_used_unix
        )
    }
}

/// Inspection snapshot of a single slot for `swarm slots status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlotStatus {
    pub kind: SlotKind,
    pub name: String,
    pub path: PathBuf,
    pub locked: bool,
    pub has_derived: bool,
    pub tree_bytes: u64,
    pub tree_exclusive_bytes: u64,
    pub tree_shared_bytes: u64,
    pub derived_bytes: u64,
    pub derived_exclusive_bytes: u64,
    pub derived_shared_bytes: u64,
    pub meta: SlotMeta,
}

/// Inspection snapshot of an entire [`SlotPool`] for `swarm slots status`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PoolStatus {
    pub repo_id: String,
    pub root: PathBuf,
    pub free_disk_bytes: u64,
    pub total_managed_bytes: u64,
    pub total_exclusive_bytes: u64,
    pub total_shared_cow_bytes: u64,
    pub slots: Vec<SlotStatus>,
}

/// Manages fixed-path persistent slots for one repository under
/// `<slots_base_root>/<repo_id>/`.
#[derive(Debug, Clone)]
pub struct SlotPool {
    slots_base_root: PathBuf,
    repo_id: String,
    root: PathBuf,
    cache_root: PathBuf,
    repo_objects: PathBuf,
    strategy: Strategy,
    budget: DiskBudget,
    max_worker_slots: usize,
}

impl SlotPool {
    /// Construct a [`SlotPool`] using explicit directories, strategy, disk budget,
    /// and maximum worker slot count.
    pub fn new(
        slots_base_root: impl Into<PathBuf>,
        repo_id: impl Into<String>,
        cache_root: impl Into<PathBuf>,
        repo_objects: impl Into<PathBuf>,
        strategy: Strategy,
        budget: DiskBudget,
        max_worker_slots: usize,
    ) -> io::Result<Self> {
        let slots_base_root = absolute_root(&slots_base_root.into())?;
        let repo_id = repo_id.into();
        validate_repo_id(&repo_id)?;
        let root = slots_base_root.join(&repo_id);
        let cache_root = absolute_root(&cache_root.into())?;
        let repo_objects = resolve_objects_dir(&absolute_root(&repo_objects.into())?);
        Ok(Self {
            slots_base_root,
            repo_id,
            root,
            cache_root,
            repo_objects,
            strategy,
            budget,
            max_worker_slots: max_worker_slots.max(1),
        })
    }

    /// Automatically detect the best local copy strategy (`Apfs` on macOS when
    /// `clonefile` works on the slots root, otherwise `Copy`).
    pub fn auto_strategy(slots_root: &Path) -> Strategy {
        if !cfg!(target_os = "macos") {
            return Strategy::Copy;
        }
        if fs::create_dir_all(slots_root).is_err() {
            return Strategy::Copy;
        }
        let pid = std::process::id();
        let probe_src = slots_root.join(format!(".cow-probe-src-{pid}"));
        let probe_dst = slots_root.join(format!(".cow-probe-dst-{pid}"));
        let _ = fs::remove_file(&probe_src);
        let _ = fs::remove_file(&probe_dst);
        let supported = fs::write(&probe_src, b"probe").is_ok()
            && crate::clonefile_raw(&probe_src, &probe_dst).is_ok();
        let _ = fs::remove_file(&probe_src);
        let _ = fs::remove_file(&probe_dst);
        if supported {
            Strategy::Apfs
        } else {
            Strategy::Copy
        }
    }

    /// Default `~/.swarm/slots` base directory (or `$SWARM_HOME/slots`).
    pub fn default_slots_base_root() -> PathBuf {
        default_swarm_home().join("slots")
    }

    /// Default `~/.swarm/cache/<repo_id>` cache directory.
    pub fn default_cache_root(repo_id: &str) -> PathBuf {
        default_swarm_home().join("cache").join(repo_id)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn slots_base_root(&self) -> &Path {
        &self.slots_base_root
    }

    pub fn cache_root(&self) -> &Path {
        &self.cache_root
    }

    pub fn repo_id(&self) -> &str {
        &self.repo_id
    }

    pub fn repo_objects(&self) -> &Path {
        &self.repo_objects
    }

    pub fn strategy(&self) -> Strategy {
        self.strategy
    }

    pub fn budget(&self) -> DiskBudget {
        self.budget
    }

    pub fn max_worker_slots(&self) -> usize {
        self.max_worker_slots
    }

    /// Canonical slot directory path for `kind`.
    pub fn slot_dir(&self, kind: SlotKind) -> PathBuf {
        self.root.join(kind.dir_name())
    }

    /// Acquire the primary `gate/` slot (blocking on `flock(LOCK_EX)` until free).
    pub fn acquire_gate(&self) -> io::Result<SlotLease> {
        self.acquire_gate_index(1, true)
    }

    /// Acquire a gate slot by 1-based index (`1` => `gate/`, `2` => `gate-2/`).
    /// When `blocking` is false, returns `WouldBlock` if the slot is currently leased.
    pub fn acquire_gate_index(&self, index: usize, blocking: bool) -> io::Result<SlotLease> {
        let kind = SlotKind::Gate(index.max(1));
        self.acquire_specific(kind, true, blocking)
    }

    /// Acquire an idle worker slot, preferring one whose `head_sha` or `built_sha`
    /// already matches `target_commit` (minimizing incremental rebuild work).
    ///
    /// Returns `io::ErrorKind::WouldBlock` if all `max_worker_slots` are currently leased.
    pub fn acquire_worker(&self, target_commit: Option<&str>) -> io::Result<SlotLease> {
        fs::create_dir_all(&self.root)?;

        // Gather existing worker slots and sort so closest-commit slots are tried first.
        let mut existing: Vec<(usize, SlotMeta, PathBuf)> = Vec::new();
        for idx in 1..=self.max_worker_slots {
            let dir = self.slot_dir(SlotKind::Worker(idx));
            if dir.is_dir() {
                let meta = SlotMeta::load(&dir);
                existing.push((idx, meta, dir));
            }
        }

        existing.sort_by(|a, b| {
            let score = |m: &SlotMeta| -> (u8, u64) {
                let sha_match = match target_commit {
                    Some(t) if !t.is_empty() && m.head_sha == t => 0,
                    Some(t) if !t.is_empty() && m.built_sha == t => 1,
                    _ => 2,
                };
                // Prefer matching SHA, then most recently used (warmest).
                (sha_match, u64::MAX - m.last_used_unix)
            };
            score(&a.1).cmp(&score(&b.1)).then(a.0.cmp(&b.0))
        });

        for (idx, _meta, _dir) in &existing {
            match self.acquire_specific(
                SlotKind::Worker(*idx),
                self.is_build_enabled(SlotKind::Worker(*idx)),
                false,
            ) {
                Ok(lease) => return Ok(lease),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }

        // No existing worker was idle; create the lowest-numbered missing slot up to max_worker_slots.
        let existing_set: BTreeSet<usize> = existing.iter().map(|(i, _, _)| *i).collect();
        for idx in 1..=self.max_worker_slots {
            if existing_set.contains(&idx) {
                continue;
            }
            match self.acquire_specific(
                SlotKind::Worker(idx),
                self.is_build_enabled(SlotKind::Worker(idx)),
                false,
            ) {
                Ok(lease) => return Ok(lease),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }

        Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            format!(
                "all {} worker slots under {} are currently leased",
                self.max_worker_slots,
                self.root.display()
            ),
        ))
    }

    /// Seed an arbitrary destination checkout tree from `gate/tree` using APFS CoW
    /// (source tree ONLY — never copying `derived/`) and attach `repo_objects` as
    /// a Git alternate. Useful for ephemeral calibration probes (`probe-b`).
    pub fn seed_tree_from_gate(&self, dest_tree: &Path) -> io::Result<()> {
        let gate_dir = self.slot_dir(SlotKind::Gate(1));
        let gate_tree = gate_dir.join("tree");
        if gate_tree.is_dir() {
            seed_source_tree(&gate_tree, dest_tree, self.strategy)?;
        } else {
            fs::create_dir_all(dest_tree)?;
        }
        init_tree_git(dest_tree, &self.repo_objects, None)?;
        let gate_meta = SlotMeta::load(&gate_dir);
        let head_sha = if !gate_meta.head_sha.is_empty() {
            Some(gate_meta.head_sha)
        } else {
            read_head(&gate_dir.join(COORD_GIT))
        };
        if gate_tree.is_dir() {
            if let Some(ref sha) = head_sha {
                if prime_index_for_cloned_tree(dest_tree, sha).is_ok() {
                    let _ = git_checked(dest_tree, &["clean", "-ffdx", "-e", ".swarm"]);
                }
            }
        }
        Ok(())
    }

    /// Run disk-floor LRU eviction for this pool.
    pub fn evict_to_floor(&self) -> io::Result<EvictionReport> {
        evict_to_floor(
            &self.slots_base_root,
            &self.repo_id,
            Some(&self.cache_root),
            self.budget,
        )
    }

    /// Inspect all slots in this pool (lock status, sizes, metadata) for `swarm slots status`.
    pub fn status(&self) -> io::Result<PoolStatus> {
        let free_disk_bytes = volume_free_bytes(&self.root).unwrap_or(0);
        let mut slots = Vec::new();
        let mut total_managed_bytes = 0u64;
        let mut total_exclusive_bytes = 0u64;
        let mut total_shared_cow_bytes = 0u64;

        if let Ok(rd) = fs::read_dir(&self.root) {
            for entry in rd.flatten() {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let Some(kind) = SlotKind::from_dir_name(&name) else {
                    continue;
                };
                let path = entry.path();
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                    continue;
                }
                let locked = slot_is_locked(&path);
                let tree_usage = dir_disk_usage(&path.join("tree")).unwrap_or_default();
                let tree_bytes = tree_usage.logical_bytes;
                let derived_dir = path.join("derived");
                let has_derived = derived_dir.is_dir();
                let derived_usage = if has_derived {
                    dir_disk_usage(&derived_dir).unwrap_or_default()
                } else {
                    Default::default()
                };
                let derived_bytes = derived_usage.logical_bytes;
                total_managed_bytes = total_managed_bytes
                    .saturating_add(tree_bytes)
                    .saturating_add(derived_bytes);
                total_exclusive_bytes = total_exclusive_bytes
                    .saturating_add(tree_usage.exclusive_bytes)
                    .saturating_add(derived_usage.exclusive_bytes);
                total_shared_cow_bytes = total_shared_cow_bytes
                    .saturating_add(tree_usage.shared_cow_bytes)
                    .saturating_add(derived_usage.shared_cow_bytes);
                let meta = SlotMeta::load(&path);
                slots.push(SlotStatus {
                    kind,
                    name,
                    path,
                    locked,
                    has_derived,
                    tree_bytes,
                    tree_exclusive_bytes: tree_usage.exclusive_bytes,
                    tree_shared_bytes: tree_usage.shared_cow_bytes,
                    derived_bytes,
                    derived_exclusive_bytes: derived_usage.exclusive_bytes,
                    derived_shared_bytes: derived_usage.shared_cow_bytes,
                    meta,
                });
            }
        }

        slots.sort_by_key(|s| s.kind);
        Ok(PoolStatus {
            repo_id: self.repo_id.clone(),
            root: self.root.clone(),
            free_disk_bytes,
            total_managed_bytes,
            total_exclusive_bytes,
            total_shared_cow_bytes,
            slots,
        })
    }

    /// Reclaim idle slot artifacts until managed disk footprint is within `max_gb`
    /// (or the pool's configured [`DiskBudget`] if `max_gb` is `None`).
    ///
    /// When `max_gb` is `Some(0.0)`, deletes `derived/` from every idle slot
    /// (including idle workers and idle gate slots in this repo) and destroys
    /// idle worker slots.
    pub fn prune(&self, max_gb: Option<f64>) -> io::Result<EvictionReport> {
        let mut report = EvictionReport::default();

        if let Some(gb) = max_gb {
            let cap_bytes = if !gb.is_finite() || gb <= 0.0 {
                0
            } else {
                (gb * (GIB as f64)).round() as u64
            };
            let current = dir_size_bytes(&self.root)?;
            if current > cap_bytes || cap_bytes == 0 {
                // First run standard eviction with max_total_bytes = cap_bytes (unless 0, handled below).
                let target_budget = DiskBudget {
                    floor_bytes: self.budget.floor_bytes,
                    max_total_bytes: cap_bytes.max(1),
                    max_build_slots: self.budget.max_build_slots,
                };
                let _ = evict_to_floor(
                    &self.slots_base_root,
                    &self.repo_id,
                    Some(&self.cache_root),
                    target_budget,
                )
                .map(|r| {
                    report.freed_bytes = report.freed_bytes.saturating_add(r.freed_bytes);
                    report.removed_cache_entries += r.removed_cache_entries;
                    report.removed_derived_dirs.extend(r.removed_derived_dirs);
                    report.removed_slots.extend(r.removed_slots);
                });

                // If still over cap_bytes, destroy idle worker slots (LRU) then idle gate derived/.
                let mut managed = dir_exclusive_bytes(&self.root)?;
                if managed > cap_bytes || cap_bytes == 0 {
                    let mut status = self.status()?;
                    status.slots.sort_by_key(|s| s.meta.last_used_unix);
                    for s in status.slots.iter().filter(|s| !s.kind.is_gate()) {
                        if managed <= cap_bytes && cap_bytes > 0 {
                            break;
                        }
                        let Some(lock) = try_lock_slot(&s.path)? else {
                            continue;
                        };
                        let sz = dir_size_bytes(&s.path)?;
                        if remove_slot_dir(&s.path, lock).is_ok() {
                            report.freed_bytes = report.freed_bytes.saturating_add(sz);
                            report.removed_slots.push(s.path.clone());
                            managed = managed.saturating_sub(sz);
                        }
                    }
                    for s in status.slots.iter().filter(|s| s.kind.is_gate()) {
                        if managed <= cap_bytes && cap_bytes > 0 {
                            break;
                        }
                        let Some(_lock) = try_lock_slot(&s.path)? else {
                            continue;
                        };
                        let derived = s.path.join("derived");
                        if derived.exists() {
                            let sz = dir_size_bytes(&derived)?;
                            if fs::remove_dir_all(&derived).is_ok() {
                                report.freed_bytes = report.freed_bytes.saturating_add(sz);
                                report.removed_derived_dirs.push(derived);
                                managed = managed.saturating_sub(sz);
                            }
                        }
                    }
                }
            }
            report.free_bytes_after = volume_free_bytes(&self.root).unwrap_or(0);
            return Ok(report);
        }

        self.evict_to_floor()
    }

    fn is_build_enabled(&self, kind: SlotKind) -> bool {
        match kind {
            SlotKind::Gate(_) => true,
            SlotKind::Worker(idx) => {
                // `build_slots == 1` reserves the single build slot for `gate/`.
                // Higher values allow worker-1..worker-(build_slots - 1) to keep `derived/`.
                self.budget.max_build_slots > 1 && idx < self.budget.max_build_slots
            }
        }
    }

    fn acquire_specific(
        &self,
        kind: SlotKind,
        build_enabled: bool,
        blocking: bool,
    ) -> io::Result<SlotLease> {
        fs::create_dir_all(&self.root)?;
        let slot_dir = self.slot_dir(kind);
        let newly_created = !slot_has_checkout(&slot_dir);
        if newly_created {
            // Check disk floor / evict idle artifacts before creating a brand-new slot.
            self.evict_to_floor()?;
        }

        fs::create_dir_all(&slot_dir)?;
        let slot_dir = slot_dir.canonicalize()?;
        let lock_path = slot_dir.join(".lock");
        let mut lock_file = match lock_slot_file(&lock_path, blocking, || {
            // Another run holds this slot. Say so instead of hanging without
            // a word, then wait for it.
            let holder = lock_holder(&lock_path)
                .map(|pid| format!(" (held by pid {pid})"))
                .unwrap_or_default();
            eprintln!(
                "swarm: waiting for the slot lock {}{holder}; another swarm run is using this repository's {} slot",
                lock_path.display(),
                kind.dir_name()
            );
        })? {
            Some(file) => file,
            None => {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("slot {} is locked", slot_dir.display()),
                ));
            }
        };
        // Whoever waits for this lock next can name its holder.
        let _ = lock_file
            .set_len(0)
            .and_then(|()| lock_file.seek(SeekFrom::Start(0)))
            .and_then(|_| writeln!(lock_file, "{}", std::process::id()));

        let lock_guard = FlockGuard::new(lock_file);
        // Nothing below may touch the tree while a process an earlier
        // coordinator started is still working in it.
        if let Err(error) = reclaim_from_previous_owner(&slot_dir) {
            if !kind.is_gate() {
                eprintln!("swarm: {error}");
            }
            return Err(error);
        }

        let tree_dir = slot_dir.join("tree");
        let derived_dir = slot_dir.join("derived");
        if build_enabled {
            fs::create_dir_all(&derived_dir)?;
        }

        let mut meta = SlotMeta::load(&slot_dir);
        let git_dir = slot_dir.join(COORD_GIT);
        let had_checkout = slot_has_checkout(&slot_dir);
        // Seed a new worker source tree via APFS CoW from `gate/tree` (source
        // ONLY, never cloning `derived/`).
        let mut seeded_head = None;
        if !had_checkout && !kind.is_gate() {
            let gate_dir = self.slot_dir(SlotKind::Gate(1));
            let gate_tree = gate_dir.join("tree");
            if gate_tree.is_dir() && slot_has_checkout(&gate_dir) {
                if tree_dir.exists() {
                    fs::remove_dir_all(&tree_dir)?;
                }
                seed_source_tree(&gate_tree, &tree_dir, self.strategy)?;
                let gate_meta = SlotMeta::load(&gate_dir);
                if !gate_meta.head_sha.is_empty() {
                    seeded_head = Some(gate_meta.head_sha);
                } else if let Some(head) = read_head(&gate_dir.join(COORD_GIT)) {
                    seeded_head = Some(head);
                }
            }
        }
        if !tree_dir.exists() {
            fs::create_dir_all(&tree_dir)?;
        }
        crate::nofollow::require_real_dir(&tree_dir)?;
        // Whoever used this slot last (a worker, or test code the gate ran)
        // could write anywhere inside `tree/`, including `.git`. Nothing in
        // there is read as Git state again: it is removed here and written
        // anew by `sync_to_commit`.
        crate::nofollow::remove_no_follow(&tree_dir.join(".git"))?;
        reset_coord_git(&slot_dir, &git_dir, kind.is_gate())?;
        write_alternates(&git_dir, None, &self.repo_objects)?;
        if let Some(ref sha) = seeded_head {
            // Never let newly seeded worker slots inherit multi-GB git-ignored
            // build dirs (e.g. `work/NativeBuild`, `work/verify/DerivedData`)
            // cloned from `gate/tree`.
            if prime_index(&git_dir, &tree_dir, sha).is_ok() {
                meta.head_sha = sha.clone();
                tree_git_checked(&git_dir, &tree_dir, &["clean", "-ffdx", "-e", ".swarm"])?;
            }
        }
        // Helper scripts and notes of the previous task never carry over.
        crate::nofollow::remove_no_follow(&tree_dir.join(".swarm"))?;

        meta.last_used_unix = now_unix();
        meta.save(&slot_dir)?;

        Ok(SlotLease {
            kind,
            slot_dir,
            tree_dir,
            git_dir,
            derived_dir,
            build_enabled,
            _lock_guard: lock_guard,
            meta,
        })
    }
}

/// Exclusive RAII lease on a persistent slot.
///
/// Holds an open file descriptor with `flock(LOCK_EX)` on `<slot_dir>/.lock`.
/// Dropping the lease (or process termination including `SIGKILL`) immediately
/// releases the lock in the OS kernel.
#[derive(Debug)]
pub struct SlotLease {
    pub kind: SlotKind,
    pub slot_dir: PathBuf,
    pub tree_dir: PathBuf,
    /// The coordinator's Git directory for `tree_dir` (`<slot_dir>/coord.git`),
    /// outside the tree and created anew for this lease. Run Git for the
    /// tree with `--git-dir=<git_dir> --work-tree=<tree_dir>`, never by
    /// starting it inside the tree.
    pub git_dir: PathBuf,
    /// Sibling directory outside `tree/` (`<slot_dir>/derived`) so `git clean`
    /// never destroys incremental build artifacts.
    pub derived_dir: PathBuf,
    /// Whether this slot is permitted to hold build artifacts in `derived_dir`.
    pub build_enabled: bool,
    _lock_guard: FlockGuard,
    meta: SlotMeta,
}

impl SlotLease {
    /// Current persisted metadata for this slot.
    pub fn meta(&self) -> &SlotMeta {
        &self.meta
    }

    /// Returns `Some(&self.derived_dir)` iff this slot is build-enabled.
    pub fn build_derived_dir(&self) -> Option<&Path> {
        self.build_enabled.then_some(self.derived_dir.as_path())
    }

    /// Update `<slot>/coord.git/objects/info/alternates` to include both the
    /// per-run `objects.git` store and the source repository's `.git/objects`.
    /// `sync_to_commit` gives the tenant's `tree/.git` the same alternates.
    pub fn attach_run_objects(
        &self,
        run_objects_dir: &Path,
        repo_objects_dir: &Path,
    ) -> io::Result<()> {
        let run_objs = resolve_objects_dir(&absolute_root(run_objects_dir)?);
        let repo_objs = resolve_objects_dir(&absolute_root(repo_objects_dir)?);
        write_alternates(&self.git_dir, Some(&run_objs), &repo_objs)
    }

    /// Record whether an incremental build is currently in flight / dirty.
    pub fn set_build_dirty(&mut self, dirty: bool) -> io::Result<()> {
        self.meta.build_dirty = dirty;
        self.meta.last_used_unix = now_unix();
        self.meta.save(&self.slot_dir)
    }

    /// Mark a build on `sha` as cleanly completed, updating both `head_sha` and
    /// `built_sha` in `meta.tsv`.
    pub fn mark_built(&mut self, sha: &str) -> io::Result<()> {
        if !sha.is_empty() {
            self.meta.head_sha = sha.to_owned();
            self.meta.built_sha = sha.to_owned();
        }
        self.meta.build_dirty = false;
        self.meta.last_used_unix = now_unix();
        self.meta.save(&self.slot_dir)
    }

    /// Persist a promoted/verified commit as both `head_sha` and `built_sha`.
    pub fn promote(&mut self, sha: &str) -> io::Result<()> {
        self.mark_built(sha)
    }

    /// Persist a promoted/verified commit directly to `meta.tsv` while holding
    /// an exclusive lease via `&self` (used when callers only have shared access
    /// to the lease, such as during train landing/publishing).
    pub fn record_promoted_on_disk(&self, sha: &str) -> io::Result<()> {
        if sha.is_empty() {
            return Ok(());
        }
        let mut meta = SlotMeta::load(&self.slot_dir);
        meta.head_sha = sha.to_owned();
        meta.built_sha = sha.to_owned();
        meta.build_dirty = false;
        meta.last_used_unix = now_unix();
        meta.save(&self.slot_dir)
    }

    /// Refresh `last_used_unix` in `meta.tsv`.
    pub fn touch(&mut self) -> io::Result<()> {
        self.meta.last_used_unix = now_unix();
        self.meta.save(&self.slot_dir)
    }

    /// Sync `tree/` cleanly to `target_commit` while preserving exact inodes and
    /// mtimes for all untouched files, and leaving sibling `derived/` untouched.
    ///
    /// Every step runs through `coord.git`, never through `tree/.git`:
    /// 1. Point `HEAD` at the target. Without an index from an earlier lease,
    ///    describe the files on disk as the target (`git read-tree`).
    /// 2. Run `git update-index -q --refresh`. With the index of the previous
    ///    lease this only compares file stats: a file is hashed again only
    ///    when its size, times or inode changed.
    /// 3. If the index or any tracked file differs from the target, run
    ///    `git reset --hard --quiet <target>`, which rewrites only those files.
    /// 4. Run `git clean -ffd -e .swarm` (operates strictly inside `tree/`, never
    ///    touching sibling `derived/`).
    /// 5. Write `tree/.git` for the tenant: `HEAD` at the target, a copy of
    ///    the index and the same alternates.
    pub fn sync_to_commit(&mut self, target_commit: &str) -> io::Result<String> {
        let (git_dir, tree) = (self.git_dir.clone(), self.tree_dir.clone());
        crate::nofollow::require_real_dir(&tree)?;
        clear_stale_git_state(&git_dir)?;

        let target_oid = tree_git_stdout(
            &git_dir,
            &tree,
            &[
                "rev-parse",
                "--verify",
                &format!("{target_commit}^{{commit}}"),
            ],
        )?;
        if !crate::nofollow::is_object_id(&target_oid) {
            return Err(io::Error::other(format!(
                "{target_commit} did not resolve to a commit"
            )));
        }
        fs::write(git_dir.join("HEAD"), format!("{target_oid}\n"))?;

        let refreshed = git_dir.join("index").is_file() && refresh_index(&git_dir, &tree);
        if !refreshed {
            // No index from an earlier lease (or one Git cannot read).
            // Describe the files on disk as `target` first, so the reset
            // below rewrites only the files that really differ and every
            // other file keeps its inode and mtime (warm builds).
            let _ = fs::remove_file(git_dir.join("index"));
            prime_index(&git_dir, &tree, &target_oid)?;
        }

        let dirty = !tree_git_stdout(
            &git_dir,
            &tree,
            &["status", "--porcelain", "--untracked-files=no"],
        )?
        .is_empty();
        if dirty {
            tree_git_checked(
                &git_dir,
                &tree,
                &["reset", "--hard", "--quiet", &target_oid],
            )?;
        }

        let clean_flags = if !self.kind.is_gate() && !self.build_enabled {
            "-ffdx"
        } else {
            "-ffd"
        };
        tree_git_checked(&git_dir, &tree, &["clean", clean_flags, "-e", ".swarm"])?;
        write_tenant_git(&git_dir, &tree, &target_oid)?;

        let disk_meta = SlotMeta::load(&self.slot_dir);
        if !disk_meta.built_sha.is_empty() && self.meta.built_sha.is_empty() {
            self.meta.built_sha = disk_meta.built_sha;
        }
        self.meta.head_sha = target_oid.clone();
        self.meta.last_used_unix = now_unix();
        self.meta.save(&self.slot_dir)?;
        Ok(target_oid)
    }
}

/// The PID a slot's current lock holder wrote into its `.lock` file.
fn lock_holder(lock_path: &Path) -> Option<u32> {
    let mut text = String::new();
    File::open(lock_path)
        .ok()?
        .take(32)
        .read_to_string(&mut text)
        .ok()?;
    text.trim().parse().ok().filter(|&pid| pid > 0)
}

/// The slot directory `tree` belongs to, if it is a persistent slot's checkout.
pub fn slot_dir_of_tree(tree: &Path) -> Option<PathBuf> {
    let slot_dir = tree.parent()?;
    (tree.file_name()? == "tree" && slot_dir.join(".lock").is_file())
        .then(|| slot_dir.to_path_buf())
}

/// The process group working in a slot, as `<slot_dir>/owner` records it.
struct SlotOwner {
    pgid: i32,
    /// `ps -o lstart=` of the group leader when it was recorded. Together
    /// with the PID it tells that process from a later one that reused the PID.
    started: String,
}

fn owner_path(slot_dir: &Path) -> PathBuf {
    slot_dir.join("owner")
}

fn read_slot_owner(slot_dir: &Path) -> Option<SlotOwner> {
    let text = fs::read_to_string(owner_path(slot_dir)).ok()?;
    let mut fields = text.trim_end_matches('\n').split('\t');
    let pgid = fields
        .next()?
        .trim()
        .parse()
        .ok()
        .filter(|&pgid| pgid > 1)?;
    Some(SlotOwner {
        pgid,
        // Normalised, so a record an older build wrote with `ps`'s day padding
        // ("Oct  3") still matches what `ps` lists now ("Oct 3").
        started: normalise_start_time(fields.next().unwrap_or("")),
    })
}

/// Record that the process group led by `pid` (an agent runner or a test
/// command) is now working in `slot_dir`. If the coordinator dies without
/// stopping it, the slot's lock is released but the process keeps editing the
/// tree: the next run that takes the slot finds this record and stops that
/// group before it resets the tree.
pub fn record_slot_owner(slot_dir: &Path, pid: u32) -> io::Result<()> {
    let started = process_start(pid).unwrap_or_default();
    let scratch = slot_dir.join("owner.new");
    fs::write(
        &scratch,
        format!("{pid}\t{started}\t{}\n", std::process::id()),
    )?;
    fs::rename(scratch, owner_path(slot_dir))
}

/// Forget the process group recorded by [`record_slot_owner`], if it is `pid`.
pub fn clear_slot_owner(slot_dir: &Path, pid: u32) {
    if read_slot_owner(slot_dir).is_some_and(|owner| i64::from(owner.pgid) == i64::from(pid)) {
        let _ = fs::remove_file(owner_path(slot_dir));
    }
}

/// A process start time as `ps` prints it, with runs of whitespace collapsed to
/// one space. `ps` pads a single-digit day ("Sat Oct  3 04:00:00 2026"), so the
/// same start time can be printed with one or two spaces; every comparison uses
/// this form.
fn normalise_start_time(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// When the process `pid` started, as `ps` prints it. `None` if it is gone.
#[cfg(target_os = "macos")]
fn process_start(pid: u32) -> Option<String> {
    // The same text `ps` gives under `LC_ALL=C TZ=UTC`, read through libproc
    // because `ps` cannot run inside the gate sandbox.
    crate::proc_table::start_time(pid)
}

/// When the process `pid` started, as `ps` prints it. `None` if it is gone.
#[cfg(not(target_os = "macos"))]
fn process_start(pid: u32) -> Option<String> {
    // A fixed locale and time zone: the text is compared with what an
    // earlier run recorded, possibly under different settings.
    let out = Command::new("ps")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .ok()?;
    let started = normalise_start_time(&String::from_utf8_lossy(&out.stdout));
    (out.status.success() && !started.is_empty()).then_some(started)
}

/// `(pid, start time)` of every process in the group `pgid`. `None` if the
/// process table could not be read.
#[cfg(target_os = "macos")]
fn group_members(pgid: i32) -> Option<Vec<(i32, String)>> {
    let pgid = u32::try_from(pgid).ok()?;
    Some(
        crate::proc_table::group_members(pgid)?
            .into_iter()
            .filter_map(|(pid, started)| Some((i32::try_from(pid).ok()?, started)))
            .collect(),
    )
}

/// `(pid, start time)` of every process in the group `pgid`. `None` if the
/// process table could not be read.
#[cfg(not(target_os = "macos"))]
fn group_members(pgid: i32) -> Option<Vec<(i32, String)>> {
    let out = Command::new("ps")
        .args(["axo", "pid=,pgid=,lstart="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let mut members = Vec::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        let mut fields = line.split_whitespace();
        let (Some(pid), Some(group)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Ok(pid), Ok(group)) = (pid.parse::<i32>(), group.parse::<i32>()) else {
            continue;
        };
        if group == pgid {
            let started = fields.collect::<Vec<_>>().join(" ");
            members.push((pid, normalise_start_time(&started)));
        }
    }
    Some(members)
}

#[cfg(unix)]
fn signal_group(pgid: i32, signal: i32) -> bool {
    extern "C" {
        fn killpg(pgrp: i32, sig: i32) -> i32;
        fn getpgrp() -> i32;
    }
    // Never group 0 (the caller's own), init, or the caller's group by number.
    // SAFETY: `getpgrp` has no preconditions and `killpg` only sends a signal.
    pgid > 1 && pgid != unsafe { getpgrp() } && unsafe { killpg(pgid, signal) } == 0
}

#[cfg(not(unix))]
fn signal_group(_pgid: i32, _signal: i32) -> bool {
    false
}

/// True while the group `pgid` has a member that can still run. On Linux a
/// group whose only members are zombies still accepts signal 0, so a killed
/// process nobody has reaped yet (its parent is busy, or PID 1 in a container
/// does not reap) would look alive forever: those are not counted.
pub fn group_running(pgid: i32) -> bool {
    signal_group(pgid, 0) && !only_zombies_left(pgid)
}

/// True if `/proc` shows that every remaining member of `pgid` is a zombie.
/// False whenever that cannot be established.
#[cfg(target_os = "linux")]
fn only_zombies_left(pgid: i32) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return false;
    };
    let mut zombies = 0usize;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        // A process that exits between the listing and the read is gone.
        let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        match proc_stat_state_and_group(&stat) {
            Some((state, group)) if group == pgid => {
                if state == 'Z' || state == 'X' {
                    zombies += 1;
                } else {
                    return false;
                }
            }
            Some(_) => {}
            // An unreadable line could be a live member.
            None => return false,
        }
    }
    zombies > 0
}

#[cfg(not(target_os = "linux"))]
fn only_zombies_left(_pgid: i32) -> bool {
    false
}

/// The state letter and process group from a `/proc/<pid>/stat` line. The
/// command name is in parentheses and may itself hold spaces and parentheses,
/// so the fields are counted from the last `)`.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
fn proc_stat_state_and_group(stat: &str) -> Option<(char, i32)> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut fields = rest.split_ascii_whitespace();
    let state = fields.next()?;
    let mut letters = state.chars();
    let (Some(letter), None) = (letters.next(), letters.next()) else {
        return None;
    };
    let _parent = fields.next()?;
    let group = fields.next()?.parse().ok()?;
    Some((letter, group))
}

fn wait_group_gone(pgid: i32, limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while group_running(pgid) {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// Called with the slot's lock held, before its tree is reset or reused. A
/// lock that is free while an `owner` record exists means the coordinator that
/// wrote the record is gone. If the recorded process group is still running
/// and is provably the same one (same leader PID and start time), stop it. If
/// it is running but cannot be verified, refuse the slot instead of resetting
/// a tree something may still be editing.
fn reclaim_from_previous_owner(slot_dir: &Path) -> io::Result<()> {
    const SIGTERM: i32 = 15;
    const SIGKILL: i32 = 9;
    let Some(owner) = read_slot_owner(slot_dir) else {
        let _ = fs::remove_file(owner_path(slot_dir));
        return Ok(());
    };
    let forget = || {
        let _ = fs::remove_file(owner_path(slot_dir));
    };
    if !group_running(owner.pgid) {
        forget();
        return Ok(());
    }
    let refuse = |why: &str| {
        io::Error::new(
            io::ErrorKind::WouldBlock,
            format!(
                "slot {} may still be in use by process group {} from an earlier swarm run ({why}). \
                 Stop it with `kill -TERM -{}` or, if it is unrelated, delete {} and try again",
                slot_dir.display(),
                owner.pgid,
                owner.pgid,
                owner_path(slot_dir).display()
            ),
        )
    };
    let Some(members) = group_members(owner.pgid) else {
        return Err(refuse("the process table could not be read"));
    };
    if members.is_empty() {
        forget();
        return Ok(());
    }
    match members.iter().find(|(pid, _)| *pid == owner.pgid) {
        None => return Err(refuse("its leader has exited, so it cannot be identified")),
        Some(_) if owner.started.is_empty() => {
            return Err(refuse(
                "its leader is running but the owner record has no start time, so it cannot be identified",
            ));
        }
        Some((_, started)) if *started == owner.started => {}
        Some(_) => {
            // The PID now belongs to a different process that started later.
            forget();
            return Ok(());
        }
    }
    eprintln!(
        "swarm: stopping process group {} that an earlier run left working in {}",
        owner.pgid,
        slot_dir.display()
    );
    signal_group(owner.pgid, SIGTERM);
    if !wait_group_gone(owner.pgid, Duration::from_secs(2)) {
        signal_group(owner.pgid, SIGKILL);
        if !wait_group_gone(owner.pgid, Duration::from_secs(2)) {
            return Err(refuse("it did not exit when killed"));
        }
    }
    forget();
    Ok(())
}

impl Drop for SlotLease {
    fn drop(&mut self) {
        // The gate tree moves through the coordinator's own Git directory. A
        // worker commits in `tree/.git`, which it may also have rewritten:
        // its HEAD is read as plain data, never by running Git inside the
        // tree.
        if self.slot_dir.is_dir() {
            let head = if self.kind.is_gate() {
                read_head(&self.git_dir)
            } else {
                read_head(&self.tree_dir.join(".git"))
            };
            if let Some(head) = head {
                let mut disk_meta = SlotMeta::load(&self.slot_dir);
                if disk_meta.head_sha != head {
                    disk_meta.head_sha = head;
                    disk_meta.last_used_unix = now_unix();
                    let _ = disk_meta.save(&self.slot_dir);
                }
            }
        }
    }
}

fn seed_source_tree(src_tree: &Path, dst_tree: &Path, strategy: Strategy) -> io::Result<()> {
    // Source tree ONLY (`skip_git = true`, `preserve_times = true`).
    // Sibling `derived/` is outside `src_tree` and is NEVER cloned.
    if strategy == Strategy::Apfs {
        clone_tree_apfs(src_tree, dst_tree, true, true)
    } else {
        copy_tree_recursive(src_tree, dst_tree, Strategy::Copy, true, true)
    }
}

/// The coordinator's Git directory of a slot, beside (never inside) `tree/`.
const COORD_GIT: &str = "coord.git";

/// True when the slot at `slot_dir` has a checkout from an earlier lease:
/// `coord.git`, or the `tree/.git` of a slot made by an older version.
fn slot_has_checkout(slot_dir: &Path) -> bool {
    slot_dir.join(COORD_GIT).join("HEAD").is_file()
        || fs::symlink_metadata(slot_dir.join("tree").join(".git")).is_ok()
}

/// Give a checkout that is not a slot (a calibration probe) its own `.git`
/// with `repo_objects` as an alternate. The caller has just created `tree_dir`.
fn init_tree_git(
    tree_dir: &Path,
    repo_objects: &Path,
    run_objects: Option<&Path>,
) -> io::Result<()> {
    if !crate::nofollow::real_dir(&tree_dir.join(".git")) {
        crate::nofollow::remove_no_follow(&tree_dir.join(".git"))?;
        git_checked(tree_dir, &["init", "--quiet"])?;
    }
    write_alternates(&tree_dir.join(".git"), run_objects, repo_objects)
}

/// Write `<git_dir>/objects/info/alternates`.
fn write_alternates(
    git_dir: &Path,
    run_objects: Option<&Path>,
    repo_objects: &Path,
) -> io::Result<()> {
    let info_dir = git_dir.join("objects").join("info");
    fs::create_dir_all(&info_dir)?;
    let mut lines: Vec<String> = Vec::new();
    if let Some(run_obj) = run_objects {
        let s = run_obj.to_string_lossy().into_owned();
        if !lines.contains(&s) {
            lines.push(s);
        }
    }
    let repo_s = repo_objects.to_string_lossy().into_owned();
    if !lines.contains(&repo_s) {
        lines.push(repo_s);
    }
    let content = format!("{}\n", lines.join("\n"));
    let alternates = info_dir.join("alternates");
    if fs::read_to_string(&alternates).ok().as_deref() != Some(content.as_str()) {
        fs::write(&alternates, content)?;
    }
    Ok(())
}

/// The commit `<git_dir>/HEAD` names, read as plain data: a full object
/// name, or a loose ref holding one. `None` for anything else.
fn read_head(git_dir: &Path) -> Option<String> {
    use crate::nofollow::{is_object_id, read_control_file, real_dir};
    if !real_dir(git_dir) {
        return None;
    }
    let text = read_control_file(&git_dir.join("HEAD"))?;
    let value = text.trim();
    if is_object_id(value) {
        return Some(value.to_owned());
    }
    let name = value.strip_prefix("ref: ")?.trim();
    let safe = name.starts_with("refs/")
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_' | b'.'));
    if !safe {
        return None;
    }
    let text = read_control_file(&git_dir.join(name))?;
    let value = text.trim();
    is_object_id(value).then(|| value.to_owned())
}

/// Replace `<slot>/coord.git` with a new, empty Git directory, so no
/// configuration, hook, attribute, exclude rule, ref or stash of an earlier
/// lease is ever read by Git again. Only the index is carried over: it lives
/// outside `tree/`, where a tenant confined to its checkout cannot write, and
/// it is what lets [`SlotLease::sync_to_commit`] find changed files by their
/// stats instead of hashing every tracked file. The files of the tree
/// (including ignored build output) are not touched.
///
/// A gate slot also keeps its object directory, because commits made in the
/// gate tree live there until they are copied into a run's object store.
///
/// `.coord-old` is the previous Git directory while this runs. If an earlier
/// call stopped after moving it aside and before its objects came back, it
/// holds the only copy of the gate's commits: it is then kept, the incomplete
/// `git_dir` is discarded, and the objects are moved back as usual.
fn reset_coord_git(slot_dir: &Path, git_dir: &Path, keep_objects: bool) -> io::Result<()> {
    use crate::nofollow::{real_dir, remove_no_follow};
    let old = slot_dir.join(".coord-old");
    let recovering = keep_objects && real_dir(&old) && real_dir(&old.join("objects"));
    let mut moved_aside = false;
    if recovering {
        remove_no_follow(git_dir)?;
    } else {
        remove_no_follow(&old)?;
        if real_dir(git_dir) {
            fs::rename(git_dir, &old)?;
            moved_aside = true;
        } else {
            remove_no_follow(git_dir)?;
        }
    }
    // Run from the slot directory: Git never starts inside the tree.
    // `git init` probes the filesystem (case folding, Unicode, file modes).
    let init = git_cmd(slot_dir)
        .args(["init", "--quiet", "--bare", "--"])
        .arg(git_dir)
        .stdin(std::process::Stdio::null())
        .output()
        .and_then(|out| {
            if out.status.success() && real_dir(git_dir) {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "could not create {}: {}",
                    git_dir.display(),
                    String::from_utf8_lossy(&out.stderr).trim()
                )))
            }
        });
    if let Err(error) = init {
        if !moved_aside {
            return Err(error);
        }
        // Put the previous Git directory back where the slot expects it.
        let restored = remove_no_follow(git_dir).and_then(|()| fs::rename(&old, git_dir));
        return Err(match restored {
            Ok(()) => error,
            Err(restore) => io::Error::other(format!(
                "{error}; could not restore {} from {}: {restore}",
                git_dir.display(),
                old.display()
            )),
        });
    }
    // The directory serves a work tree named on each command line.
    let config = fs::read_to_string(git_dir.join("config"))?;
    fs::write(
        git_dir.join("config"),
        config.replace("bare = true", "bare = false"),
    )?;
    let old_index = old.join("index");
    if fs::symlink_metadata(&old_index).is_ok_and(|meta| meta.is_file()) {
        fs::rename(&old_index, git_dir.join("index"))?;
    }
    let old_objects = old.join("objects");
    if keep_objects && real_dir(&old_objects) {
        remove_no_follow(&git_dir.join("objects"))?;
        fs::rename(&old_objects, git_dir.join("objects"))?;
        // Rewritten by `write_alternates`; never inherited.
        remove_no_follow(&git_dir.join("objects/info/alternates"))?;
    }
    remove_no_follow(&old)
}

/// Write `<tree>/.git` for the tenant of the slot: a repository at `head`
/// with a copy of the coordinator's index and the same alternates. A worker
/// commits there; tests ask it read-only questions. It is built from
/// `coord.git` only, and the coordinator does not read it again.
fn write_tenant_git(git_dir: &Path, tree_dir: &Path, head: &str) -> io::Result<()> {
    use crate::nofollow::{remove_no_follow, require_real_dir, DirHandle, DIR_HANDLES};
    if DIR_HANDLES {
        // The previous tenant wrote in this tree. The tree is opened once,
        // without following a symlink, and `.git` is built through that
        // descriptor: nothing swapped in while this runs is followed.
        let tree = DirHandle::open(tree_dir)?;
        tree.remove_at(".git")?;
        let dot_git = tree.create_dir_at(".git")?;
        dot_git.create_dir_at("refs")?;
        dot_git
            .create_dir_at("info")?
            .write_file_at("exclude", b"", false)?;
        let objects_info = dot_git.descend(Path::new("objects/info"), true)?;
        // The coordinator's own `git init` wrote this file for this filesystem.
        dot_git.write_file_at("config", &fs::read(git_dir.join("config"))?, false)?;
        let alternates = git_dir.join("objects/info/alternates");
        if alternates.is_file() {
            objects_info.write_file_at("alternates", &fs::read(alternates)?, false)?;
        }
        dot_git.write_file_at("HEAD", format!("{head}\n").as_bytes(), false)?;
        let index = git_dir.join("index");
        if index.is_file() {
            dot_git.write_file_at("index", &fs::read(index)?, false)?;
        }
        return Ok(());
    }
    require_real_dir(tree_dir)?;
    let dot_git = tree_dir.join(".git");
    remove_no_follow(&dot_git)?;
    fs::create_dir(&dot_git)?;
    fs::create_dir(dot_git.join("refs"))?;
    fs::create_dir(dot_git.join("info"))?;
    fs::write(dot_git.join("info/exclude"), "")?;
    fs::create_dir_all(dot_git.join("objects/info"))?;
    // The coordinator's own `git init` wrote this file for this filesystem.
    fs::copy(git_dir.join("config"), dot_git.join("config"))?;
    let alternates = git_dir.join("objects/info/alternates");
    if alternates.is_file() {
        fs::copy(alternates, dot_git.join("objects/info/alternates"))?;
    }
    fs::write(dot_git.join("HEAD"), format!("{head}\n"))?;
    let index = git_dir.join("index");
    if index.is_file() {
        fs::copy(index, dot_git.join("index"))?;
    }
    Ok(())
}

/// Bring the stat cache of the index up to date. False when Git cannot read
/// the index at all.
fn refresh_index(git_dir: &Path, tree_dir: &Path) -> bool {
    // `--refresh` exits non-zero when files need an update, which is fine;
    // an unreadable index is reported by `ls-files`.
    let _ = tree_git(git_dir, tree_dir)
        .args(["update-index", "-q", "--refresh"])
        .output();
    tree_git(git_dir, tree_dir)
        .args(["ls-files", "--stage", "-z"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// Point `HEAD` at `commit_sha` (detached) and populate the index from that
/// commit's tree without rewriting working-tree files, then record their
/// stats. This hashes every tracked file once.
fn prime_index(git_dir: &Path, tree_dir: &Path, commit_sha: &str) -> io::Result<()> {
    if !crate::nofollow::is_object_id(commit_sha) {
        return Err(io::Error::other("slot head is not a commit id"));
    }
    fs::write(git_dir.join("HEAD"), format!("{commit_sha}\n"))?;
    tree_git_checked(git_dir, tree_dir, &["read-tree", commit_sha])?;
    let _ = tree_git(git_dir, tree_dir)
        .args(["update-index", "-q", "--refresh"])
        .output();
    Ok(())
}

/// [`prime_index`] for a checkout with its own `.git` (a calibration probe).
fn prime_index_for_cloned_tree(tree_dir: &Path, commit_sha: &str) -> io::Result<()> {
    git_checked(tree_dir, &["update-ref", "--no-deref", "HEAD", commit_sha])?;
    git_checked(tree_dir, &["read-tree", commit_sha])?;
    let _ = git_cmd(tree_dir)
        .args(["update-index", "-q", "--refresh"])
        .output();
    Ok(())
}

fn clear_stale_git_state(git_dir: &Path) -> io::Result<()> {
    if !git_dir.is_dir() {
        return Ok(());
    }
    for name in [
        "index.lock",
        "HEAD.lock",
        "MERGE_HEAD",
        "MERGE_MSG",
        "MERGE_MODE",
        "REBASE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "BISECT_LOG",
    ] {
        let p = git_dir.join(name);
        if p.exists() {
            let _ = fs::remove_file(&p);
        }
    }
    for dir_name in ["rebase-merge", "rebase-apply"] {
        let p = git_dir.join(dir_name);
        if p.is_dir() {
            let _ = fs::remove_dir_all(&p);
        }
    }
    Ok(())
}

fn resolve_objects_dir(path: &Path) -> PathBuf {
    let nested = path.join("objects");
    if nested.is_dir() {
        return nested.canonicalize().unwrap_or(nested);
    }
    let dot_git = path.join(".git").join("objects");
    if dot_git.is_dir() {
        return dot_git.canonicalize().unwrap_or(dot_git);
    }
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

fn remove_slot_dir(slot_dir: &Path, lock: FlockGuard) -> io::Result<()> {
    if let Ok(rd) = fs::read_dir(slot_dir) {
        for entry in rd.flatten() {
            if entry.file_name() == ".lock" {
                continue;
            }
            let p = entry.path();
            if fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
                let _ = fs::remove_dir_all(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
    let _ = fs::remove_file(slot_dir.join(".lock"));
    drop(lock);
    fs::remove_dir_all(slot_dir)
}

fn validate_repo_id(repo_id: &str) -> io::Result<()> {
    if !repo_id.is_empty()
        && !repo_id.starts_with('.')
        && repo_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid repo_id: {repo_id:?}"),
        ))
    }
}

fn default_swarm_home() -> PathBuf {
    if let Ok(custom) = std::env::var("SWARM_HOME") {
        if !custom.trim().is_empty() {
            return PathBuf::from(custom);
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        return PathBuf::from(home).join(".swarm");
    }
    std::env::temp_dir().join(".swarm")
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

use crate::git::git_command as git_cmd;

/// A Git process for the slot checkout `tree_dir` through the coordinator's
/// Git directory. Nothing inside the tree is read as Git state.
fn tree_git(git_dir: &Path, tree_dir: &Path) -> Command {
    let mut cmd = git_cmd(tree_dir);
    cmd.args([
        "-c",
        "core.splitIndex=false",
        "-c",
        "maintenance.auto=false",
        "-c",
        "diff.ignoreSubmodules=all",
    ]);
    let mut git_dir_arg = std::ffi::OsString::from("--git-dir=");
    git_dir_arg.push(git_dir);
    let mut work_tree_arg = std::ffi::OsString::from("--work-tree=");
    work_tree_arg.push(tree_dir);
    cmd.arg(git_dir_arg).arg(work_tree_arg);
    cmd
}

fn tree_git_output(
    git_dir: &Path,
    tree_dir: &Path,
    args: &[&str],
) -> io::Result<std::process::Output> {
    let out = tree_git(git_dir, tree_dir).args(args).output()?;
    if out.status.success() {
        Ok(out)
    } else {
        Err(io::Error::other(format!(
            "git {} in {} failed ({}): {}",
            args.join(" "),
            tree_dir.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

fn tree_git_checked(git_dir: &Path, tree_dir: &Path, args: &[&str]) -> io::Result<()> {
    tree_git_output(git_dir, tree_dir, args).map(|_| ())
}

fn tree_git_stdout(git_dir: &Path, tree_dir: &Path, args: &[&str]) -> io::Result<String> {
    tree_git_output(git_dir, tree_dir, args)
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn git_checked(dir: &Path, args: &[&str]) -> io::Result<()> {
    let out = git_cmd(dir).args(args).output()?;
    if out.status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "git {} in {} failed ({}): {}",
            args.join(" "),
            dir.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

#[cfg(test)]
fn git_stdout(dir: &Path, args: &[&str]) -> io::Result<String> {
    let out = git_cmd(dir).args(args).output()?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(io::Error::other(format!(
            "git {} in {} failed ({}): {}",
            args.join(" "),
            dir.display(),
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::disk::flock_exclusive;
    use std::fs::OpenOptions;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::thread;
    use std::time::Duration;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "swarm-slot-{label}-{}-{}",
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

    fn meta_temp_files(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(".meta-") && name.ends_with(".tmp"))
            .collect()
    }

    #[test]
    fn failed_meta_save_names_meta_file_and_leaves_no_temp_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new("meta-readonly");
        let slot = dir.0.join("slot");
        fs::create_dir_all(&slot).unwrap();
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o555)).unwrap();
        if fs::write(slot.join("probe"), b"").is_ok() {
            // Root ignores directory permissions, so this save cannot fail here.
            eprintln!("skipped: directory permissions do not apply to this user");
            fs::set_permissions(&slot, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }
        let err = SlotMeta::default().save(&slot).unwrap_err();
        fs::set_permissions(&slot, fs::Permissions::from_mode(0o755)).unwrap();
        let target = slot.join("meta.tsv");
        assert!(
            err.to_string().contains(&target.display().to_string()),
            "error should name {}: {err}",
            target.display()
        );
        assert!(meta_temp_files(&slot).is_empty());
    }

    #[test]
    fn failed_meta_rename_removes_the_temp_file() {
        let dir = TempDir::new("meta-rename");
        // A directory at meta.tsv lets the temp file be written but not renamed over it.
        fs::create_dir_all(dir.0.join("meta.tsv")).unwrap();
        let err = SlotMeta::default().save(&dir.0).unwrap_err();
        assert!(err.to_string().contains("meta.tsv"), "{err}");
        assert!(meta_temp_files(&dir.0).is_empty());
    }

    fn init_sample_repo(dir: &Path) -> (String, String) {
        fs::create_dir_all(dir.join("src")).unwrap();
        git_checked(dir, &["init", "--quiet"]).unwrap();
        fs::write(dir.join("src/a.txt"), "alpha v1\n").unwrap();
        fs::write(dir.join("src/b.txt"), "beta v1\n").unwrap();
        git_checked(dir, &["add", "."]).unwrap();
        git_checked(dir, &["commit", "--quiet", "-m", "c1"]).unwrap();
        let c1 = git_stdout(dir, &["rev-parse", "HEAD"]).unwrap();

        fs::write(dir.join("src/b.txt"), "beta v2\n").unwrap();
        git_checked(dir, &["add", "src/b.txt"]).unwrap();
        git_checked(dir, &["commit", "--quiet", "-m", "c2"]).unwrap();
        let c2 = git_stdout(dir, &["rev-parse", "HEAD"]).unwrap();
        (c1, c2)
    }

    fn test_pool(
        tmp: &TempDir,
        repo: &Path,
        max_build_slots: usize,
        max_workers: usize,
    ) -> SlotPool {
        let slots_base = tmp.0.join("slots");
        let cache = tmp.0.join("cache/demo-12345678");
        let strategy = SlotPool::auto_strategy(&slots_base);
        SlotPool::new(
            &slots_base,
            "demo-12345678",
            &cache,
            repo.join(".git/objects"),
            strategy,
            DiskBudget {
                floor_bytes: 0,
                max_total_bytes: 0,
                max_build_slots,
            },
            max_workers,
        )
        .unwrap()
    }

    #[test]
    fn sync_preserves_untouched_inodes_mtimes_and_keeps_derived_outside_tree() {
        let tmp = TempDir::new("mtime-derived");
        let repo = tmp.0.join("repo");
        let (c1, c2) = init_sample_repo(&repo);
        let pool = test_pool(&tmp, &repo, 1, 2);

        let mut gate = pool.acquire_gate().unwrap();
        assert_eq!(gate.sync_to_commit(&c1).unwrap(), c1);

        // Place build artifact in sibling `derived/` and untracked junk inside `tree/`.
        let artifact = gate.derived_dir.join("build.db");
        fs::write(&artifact, "llbuild-state").unwrap();
        let junk = gate.tree_dir.join("untracked.tmp");
        fs::write(&junk, "delete-me").unwrap();
        let swarm_tool = gate.tree_dir.join(".swarm/land");
        fs::create_dir_all(swarm_tool.parent().unwrap()).unwrap();
        fs::write(&swarm_tool, "#!/bin/sh\n").unwrap();

        // Also plant stale `.git/index.lock` and `MERGE_HEAD` to ensure sync clears them.
        fs::write(gate.git_dir.join("index.lock"), "stale").unwrap();
        fs::write(gate.git_dir.join("MERGE_HEAD"), &c1).unwrap();

        // Record inode + mtime of untouched `src/a.txt`.
        let a_path = gate.tree_dir.join("src/a.txt");
        let meta_before = fs::symlink_metadata(&a_path).unwrap();
        let mtime_before = meta_before.modified().unwrap();
        #[cfg(unix)]
        let ino_before = {
            use std::os::unix::fs::MetadataExt;
            meta_before.ino()
        };

        // Ensure clock ticks past any coarse timestamp granularity.
        thread::sleep(Duration::from_millis(20));

        // Sync from c1 -> c2 (only src/b.txt changed!).
        assert_eq!(gate.sync_to_commit(&c2).unwrap(), c2);

        let meta_after = fs::symlink_metadata(&a_path).unwrap();
        assert_eq!(meta_after.modified().unwrap(), mtime_before);
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(meta_after.ino(), ino_before);
        }

        // Updated file has new content, untracked junk was cleaned, `.swarm/` survived,
        // and sibling `derived/` was untouched!
        assert_eq!(
            fs::read_to_string(gate.tree_dir.join("src/b.txt")).unwrap(),
            "beta v2\n"
        );
        assert!(!junk.exists());
        assert!(swarm_tool.exists());
        assert_eq!(fs::read_to_string(&artifact).unwrap(), "llbuild-state");
        assert!(!gate.git_dir.join("index.lock").exists());
        assert!(!gate.git_dir.join("MERGE_HEAD").exists());
    }

    #[cfg(unix)]
    fn spawn_group(script: &str) -> std::process::Child {
        use std::os::unix::process::CommandExt;
        Command::new("sh")
            .args(["-c", script])
            .process_group(0)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap()
    }

    #[cfg(unix)]
    #[test]
    fn a_process_group_left_in_a_slot_is_stopped_before_the_slot_is_reused() {
        let tmp = TempDir::new("orphan");
        let repo = tmp.0.join("repo");
        let (c1, _) = init_sample_repo(&repo);
        let pool = test_pool(&tmp, &repo, 1, 2);
        let slot_dir = {
            let mut lease = pool.acquire_gate().unwrap();
            lease.sync_to_commit(&c1).unwrap();
            lease.slot_dir.clone()
        };
        assert_eq!(
            slot_dir_of_tree(&slot_dir.join("tree")),
            Some(slot_dir.clone())
        );
        assert_eq!(slot_dir_of_tree(&repo), None);

        // An agent whose coordinator died: the lock is free, the record is not.
        let mut orphan = spawn_group("sleep 300 & sleep 300");
        record_slot_owner(&slot_dir, orphan.id()).unwrap();
        assert!(slot_dir.join("owner").is_file());

        let lease = pool.acquire_gate().unwrap();
        let status = orphan.wait().unwrap();
        assert!(!status.success(), "the orphan must have been killed");
        assert!(
            !signal_group(orphan.id() as i32, 0),
            "its whole group is gone"
        );
        assert!(!slot_dir.join("owner").exists());
        drop(lease);

        // A record that names a dead group is simply dropped.
        record_slot_owner(&slot_dir, orphan.id()).unwrap();
        drop(pool.acquire_gate().unwrap());
        assert!(!slot_dir.join("owner").exists());
    }

    #[test]
    fn a_proc_stat_line_gives_the_state_and_group_whatever_the_command_is_called() {
        assert_eq!(
            proc_stat_state_and_group("51368 (sleep) Z 51294 51368 51294 0 -1 4227084"),
            Some(('Z', 51368))
        );
        assert_eq!(
            proc_stat_state_and_group("7 (a) b (c) S) R 1 42 42 0"),
            Some(('R', 42))
        );
        assert_eq!(proc_stat_state_and_group("7 (sh) S 1"), None);
        assert_eq!(proc_stat_state_and_group("7 (sh) SS 1 2"), None);
        assert_eq!(proc_stat_state_and_group("7 sh S 1 2"), None);
        assert_eq!(proc_stat_state_and_group("7 (sh) S 1 x"), None);
    }

    #[cfg(unix)]
    #[test]
    fn a_killed_group_nobody_has_reaped_does_not_count_as_running() {
        // Keep one member so waiting for the leader reaps the entire
        // group, even on shells that fork for their last command.
        let mut child = spawn_group("exec sleep 300");
        let pgid = child.id() as i32;
        assert!(group_running(pgid));
        signal_group(pgid, 9);
        // Not reaped yet: on Linux the zombie still accepts signal 0.
        assert!(wait_group_gone(pgid, Duration::from_secs(5)));
        child.wait().unwrap();
        assert!(!group_running(pgid));
    }

    #[cfg(unix)]
    #[test]
    fn a_recycled_pid_in_a_slot_record_is_left_alone() {
        let tmp = TempDir::new("recycled");
        let repo = tmp.0.join("repo");
        init_sample_repo(&repo);
        let pool = test_pool(&tmp, &repo, 1, 2);
        let slot_dir = pool.acquire_gate().unwrap().slot_dir.clone();

        // Same PID, different start time: an unrelated process.
        let mut bystander = spawn_group("sleep 300");
        fs::write(
            slot_dir.join("owner"),
            format!("{}\tThu Jan  1 00:00:00 1970\t1\n", bystander.id()),
        )
        .unwrap();
        drop(pool.acquire_gate().unwrap());
        assert!(
            bystander.try_wait().unwrap().is_none(),
            "a bystander was killed"
        );
        assert!(!slot_dir.join("owner").exists());

        // A live group that cannot be identified makes the slot refuse.
        fs::write(slot_dir.join("owner"), format!("{}\t\t1\n", bystander.id())).unwrap();
        let refused = pool.acquire_gate().unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
        assert!(
            refused.to_string().contains("may still be in use"),
            "{refused}"
        );
        assert!(bystander.try_wait().unwrap().is_none());
        let _ = bystander.kill();
        let _ = bystander.wait();

        // Clearing only removes the record of the group that is named.
        record_slot_owner(&slot_dir, 4_000_000).unwrap();
        clear_slot_owner(&slot_dir, 4_000_001);
        assert!(slot_dir.join("owner").exists());
        clear_slot_owner(&slot_dir, 4_000_000);
        assert!(!slot_dir.join("owner").exists());
    }

    #[test]
    fn a_start_time_is_normalised_whatever_the_day_padding() {
        assert_eq!(
            normalise_start_time("Sat Oct  3 04:00:00 2026"),
            "Sat Oct 3 04:00:00 2026"
        );
        assert_eq!(
            normalise_start_time("Tue Oct 13 04:00:00 2026\n"),
            "Tue Oct 13 04:00:00 2026"
        );
    }

    #[test]
    fn a_recorded_start_time_matches_a_listed_one_despite_day_padding() {
        let tmp = TempDir::new("start-padding");
        let slot_dir = tmp.0.join("slot");
        fs::create_dir_all(&slot_dir).unwrap();

        // An owner record written by an older build, with `ps`'s padding.
        fs::write(owner_path(&slot_dir), "4242\tSat Oct  3 04:00:00 2026\t1\n").unwrap();
        let owner = read_slot_owner(&slot_dir).unwrap();
        assert_eq!(owner.started, "Sat Oct 3 04:00:00 2026");

        // `ps` lists the same process with a single space.
        let listed = normalise_start_time("Sat Oct 3 04:00:00 2026");
        assert_eq!(owner.started, listed);
    }

    #[test]
    fn a_held_slot_lock_names_its_holder() {
        let tmp = TempDir::new("holder");
        let repo = tmp.0.join("repo");
        init_sample_repo(&repo);
        let pool = test_pool(&tmp, &repo, 1, 2);
        let lease = pool.acquire_gate().unwrap();
        assert_eq!(
            lock_holder(&lease.slot_dir.join(".lock")),
            Some(std::process::id())
        );
        // A second taker that may not wait is told the slot is busy.
        let busy = pool.acquire_gate_index(1, false).unwrap_err();
        assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn status_reports_slot_held_by_exclusive_lock_as_locked() {
        let tmp = TempDir::new("status-held");
        let repo = tmp.0.join("repo");
        init_sample_repo(&repo);
        let pool = test_pool(&tmp, &repo, 1, 2);
        let slot = pool.root().join("gate");
        fs::create_dir_all(&slot).unwrap();
        let holder = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(slot.join(".lock"))
            .unwrap();
        flock_exclusive(&holder).unwrap();

        let st = pool.status().unwrap();
        assert_eq!(st.slots.len(), 1);
        assert!(
            st.slots[0].locked,
            "an exclusive holder must show as locked"
        );

        drop(holder);
        let st = pool.status().unwrap();
        assert!(!st.slots[0].locked, "a released slot must show as unlocked");
    }

    #[test]
    fn status_of_slot_without_lock_file_reports_unlocked_and_creates_nothing() {
        let tmp = TempDir::new("status-no-lock");
        let repo = tmp.0.join("repo");
        init_sample_repo(&repo);
        let pool = test_pool(&tmp, &repo, 1, 2);
        let slot = pool.root().join("worker-1");
        fs::create_dir_all(&slot).unwrap();

        let st = pool.status().unwrap();
        assert_eq!(st.slots.len(), 1);
        assert!(
            !st.slots[0].locked,
            "a slot with no .lock file is not locked"
        );
        assert!(!slot.join(".lock").exists(), "status must not create .lock");
    }

    #[test]
    fn flock_provides_mutual_exclusion_and_releases_on_drop() {
        let tmp = TempDir::new("flock");
        let repo = tmp.0.join("repo");
        let (c1, _) = init_sample_repo(&repo);
        let pool = test_pool(&tmp, &repo, 1, 2);

        let mut g1 = pool.acquire_gate_index(1, false).unwrap();
        g1.sync_to_commit(&c1).unwrap();

        // Non-blocking acquire on the same gate slot must fail with WouldBlock.
        let err = pool.acquire_gate_index(1, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);

        // Status reports the slot as locked.
        let st = pool.status().unwrap();
        assert_eq!(st.slots.len(), 1);
        assert!(st.slots[0].locked);

        drop(g1);

        // Immediately re-acquirable after drop.
        let g2 = pool.acquire_gate_index(1, false).unwrap();
        assert_eq!(g2.meta().head_sha, c1);
    }

    #[test]
    fn worker_seeding_clones_source_only_never_derived_and_attaches_run_objects() {
        let tmp = TempDir::new("worker-seed");
        let repo = tmp.0.join("repo");
        let (c1, c2) = init_sample_repo(&repo);
        let pool = test_pool(&tmp, &repo, 1, 2);

        // Warm gate slot at c2 with a big derived/ directory.
        let mut gate = pool.acquire_gate().unwrap();
        gate.sync_to_commit(&c2).unwrap();
        fs::write(gate.derived_dir.join("xcode.pcm"), "huge-derived-data").unwrap();

        // Acquire worker-1 while build_slots = 1 (gate-only build slot mode).
        let mut w1 = pool.acquire_worker(Some(&c2)).unwrap();
        assert_eq!(w1.kind, SlotKind::Worker(1));
        assert!(!w1.build_enabled);
        assert!(w1.build_derived_dir().is_none());
        // Gate's derived/ MUST NOT be cloned into worker-1!
        assert!(!w1.derived_dir.exists());

        // Attach a per-run bare objects.git and verify alternates has both paths.
        let run_objects = tmp.0.join("run-1/objects.git");
        fs::create_dir_all(run_objects.join("objects")).unwrap();
        w1.attach_run_objects(&run_objects, &repo.join(".git/objects"))
            .unwrap();
        let alternates = fs::read_to_string(w1.git_dir.join("objects/info/alternates")).unwrap();
        let lines: Vec<&str> = alternates.lines().collect();
        assert_eq!(lines.len(), 2, "{alternates}");
        assert!(lines[0].ends_with("objects.git/objects"), "{alternates}");
        assert!(lines[1].ends_with(".git/objects"), "{alternates}");

        // Sync worker-1 to c1 works cleanly and preserves untouched src/a.txt mtime.
        let a_meta = fs::symlink_metadata(w1.tree_dir.join("src/a.txt")).unwrap();
        thread::sleep(Duration::from_millis(20));
        assert_eq!(w1.sync_to_commit(&c1).unwrap(), c1);
        assert_eq!(
            fs::symlink_metadata(w1.tree_dir.join("src/a.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            a_meta.modified().unwrap()
        );
        assert_eq!(
            fs::read_to_string(w1.tree_dir.join("src/b.txt")).unwrap(),
            "beta v1\n"
        );

        // Acquire worker-2 while worker-1 is still held; acquiring a 3rd must WouldBlock.
        let _w2 = pool.acquire_worker(Some(&c2)).unwrap();
        assert_eq!(
            pool.acquire_worker(Some(&c2)).unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );

        // Drop workers and test `prune(Some(0.0))` removes idle worker slots while keeping locked gate.
        drop(w1);
        drop(_w2);
        let report = pool.prune(Some(0.0)).unwrap();
        assert_eq!(report.removed_slots.len(), 2);
        // Gate is still locked so its derived/ is preserved!
        assert!(gate.derived_dir.join("xcode.pcm").exists());
    }

    #[test]
    fn worker_seeding_and_sync_clean_git_ignored_build_dirs_and_persist_meta() {
        let tmp = TempDir::new("worker-clean-ignored");
        let repo = tmp.0.join("repo");
        let (c1, c2) = init_sample_repo(&repo);
        // Add `.gitignore` ignoring `work/` on top of c2.
        fs::write(repo.join(".gitignore"), "work/\n").unwrap();
        git_checked(&repo, &["add", ".gitignore"]).unwrap();
        git_checked(&repo, &["commit", "--quiet", "-m", "ignore work"]).unwrap();
        let c3 = git_stdout(&repo, &["rev-parse", "HEAD"]).unwrap();

        let pool = test_pool(&tmp, &repo, 1, 2);

        // Populate `gate/tree` with multi-MB git-ignored build dirs (`work/NativeBuild`
        // and `work/verify/DerivedData`), simulating a nested Swift/Xcode layout.
        let mut gate = pool.acquire_gate().unwrap();
        gate.sync_to_commit(&c3).unwrap();
        gate.mark_built(&c3).unwrap();
        fs::create_dir_all(gate.tree_dir.join("work/NativeBuild")).unwrap();
        fs::create_dir_all(gate.tree_dir.join("work/verify/DerivedData")).unwrap();
        fs::write(
            gate.tree_dir.join("work/NativeBuild/native.o"),
            vec![7u8; 65_536],
        )
        .unwrap();
        fs::write(
            gate.tree_dir.join("work/verify/DerivedData/cache.db"),
            vec![9u8; 65_536],
        )
        .unwrap();

        // Acquire lightweight worker-1 (build_slots = 1 => build_enabled = false).
        // Seeding from `gate/tree` MUST clean ignored `work/` build dirs while leaving
        // `gate/tree/work/` warm and intact!
        let mut w1 = pool.acquire_worker(Some(&c3)).unwrap();
        assert!(!w1.build_enabled);
        assert!(
            !w1.tree_dir.join("work").exists(),
            "worker-1 must not inherit gate/tree/work/ ignored build artifacts"
        );
        assert!(gate.tree_dir.join("work/NativeBuild/native.o").is_file());

        // Even if ignored files appear later in a non-build worker slot, `sync_to_commit`
        // cleans them while preserving `.swarm/`.
        fs::create_dir_all(w1.tree_dir.join("work/temp")).unwrap();
        fs::write(w1.tree_dir.join("work/temp/stale.bin"), "stale").unwrap();
        fs::create_dir_all(w1.tree_dir.join(".swarm")).unwrap();
        fs::write(w1.tree_dir.join(".swarm/land"), "#!/bin/sh\n").unwrap();

        w1.sync_to_commit(&c3).unwrap();
        assert!(!w1.tree_dir.join("work").exists());
        assert!(w1.tree_dir.join(".swarm/land").is_file());

        // Gate slot keeps its ignored `work/` artifacts across `sync_to_commit`.
        gate.sync_to_commit(&c3).unwrap();
        assert!(gate.tree_dir.join("work/NativeBuild/native.o").is_file());

        // `record_promoted_on_disk` and `promote` persist both `head_sha` and `built_sha`.
        gate.record_promoted_on_disk(&c2).unwrap();
        let st = pool.status().unwrap();
        let gate_st = st
            .slots
            .iter()
            .find(|s| s.kind == SlotKind::Gate(1))
            .unwrap();
        assert_eq!(gate_st.meta.head_sha, c2);
        assert_eq!(gate_st.meta.built_sha, c2);

        // When the coordinator moves the gate tree before Drop, Drop syncs
        // `head_sha` to meta.tsv. A `tree/.git` that test code moved is not
        // believed.
        tree_git_checked(
            &gate.git_dir,
            &gate.tree_dir,
            &["reset", "--hard", "--quiet", &c1],
        )
        .unwrap();
        fs::write(gate.tree_dir.join(".git/HEAD"), format!("{c3}\n")).unwrap();
        drop(gate);
        let st_after = pool.status().unwrap();
        let gate_after = st_after
            .slots
            .iter()
            .find(|s| s.kind == SlotKind::Gate(1))
            .unwrap();
        assert_eq!(gate_after.meta.head_sha, c1);
        assert_eq!(gate_after.meta.built_sha, c2);
    }

    #[cfg(unix)]
    #[test]
    fn a_poisoned_slot_repository_is_never_read_when_the_slot_is_leased_again() {
        let tmp = TempDir::new("poisoned-lease");
        let repo = tmp.0.join("repo");
        let (c1, c2) = init_sample_repo(&repo);
        fs::write(repo.join(".gitignore"), "build/\n").unwrap();
        git_checked(&repo, &["add", ".gitignore"]).unwrap();
        git_checked(&repo, &["commit", "--quiet", "-m", "ignore build"]).unwrap();
        let c3 = git_stdout(&repo, &["rev-parse", "HEAD"]).unwrap();
        let _ = (c1, c2);
        // Two build slots, so worker-1 keeps ignored build output warm.
        let pool = test_pool(&tmp, &repo, 2, 1);
        let marks = tmp.0.join("marks");
        fs::create_dir_all(&marks).unwrap();
        let outside = tmp.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("precious.txt"), "precious\n").unwrap();

        let mut lease = pool.acquire_worker(Some(&c3)).unwrap();
        lease.sync_to_commit(&c3).unwrap();
        assert!(lease.build_enabled);
        let tree = lease.tree_dir.clone();
        fs::create_dir_all(tree.join("build")).unwrap();
        fs::write(tree.join("build/out.o"), "warm").unwrap();
        let untouched = fs::symlink_metadata(tree.join("src/b.txt")).unwrap();
        thread::sleep(Duration::from_millis(20));

        // What a worker with write access to its checkout can leave behind.
        let trap = |name: &str| format!("touch {}/{name}", marks.display());
        for (key, value) in [
            ("core.fsmonitor", format!("{}; false", trap("fsmonitor"))),
            ("filter.evil.clean", format!("{}; cat", trap("clean"))),
            ("filter.evil.smudge", format!("{}; cat", trap("smudge"))),
            ("core.hooksPath", ".git/evil-hooks".to_owned()),
        ] {
            let status = git_cmd(&tree)
                .args(["config", key, &value])
                .status()
                .unwrap();
            assert!(status.success());
        }
        fs::create_dir_all(tree.join(".git/evil-hooks")).unwrap();
        for hook in [
            "post-checkout",
            "post-index-change",
            "reference-transaction",
        ] {
            let path = tree.join(".git/evil-hooks").join(hook);
            fs::write(&path, format!("#!/bin/sh\n{}\n", trap("hook"))).unwrap();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::write(tree.join(".git/info/attributes"), "* filter=evil\n").unwrap();
        fs::write(tree.join(".git/info/exclude"), "src/\nplanted.txt\n").unwrap();
        fs::create_dir_all(tree.join(".git/refs")).unwrap();
        fs::write(tree.join(".git/refs/stash"), format!("{c3}\n")).unwrap();
        fs::write(tree.join("planted.txt"), "hidden by the exclude file\n").unwrap();
        fs::write(tree.join("src/a.txt"), "tampered\n").unwrap();
        std::os::unix::fs::symlink(&outside, tree.join(".swarm")).unwrap();
        drop(lease);
        assert!(
            !marks.join("fsmonitor").exists(),
            "releasing the slot ran Git"
        );

        let mut lease = pool.acquire_worker(Some(&c3)).unwrap();
        assert_eq!(lease.sync_to_commit(&c3).unwrap(), c3);
        let found: Vec<_> = fs::read_dir(&marks)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert!(
            found.is_empty(),
            "the lease ran planted commands: {found:?}"
        );

        let config = fs::read_to_string(tree.join(".git/config")).unwrap();
        assert!(
            !config.contains("fsmonitor") && !config.contains("evil"),
            "{config}"
        );
        assert!(!tree.join(".git/evil-hooks").exists());
        assert!(!tree.join(".git/info/attributes").exists());
        assert!(!tree.join(".git/refs/stash").exists());
        let exclude = fs::read_to_string(tree.join(".git/info/exclude")).unwrap_or_default();
        assert!(!exclude.contains("planted.txt"), "{exclude}");
        // The lease works: tracked files are restored, strays are gone,
        // `.swarm` was removed without following it, build output stays warm.
        assert_eq!(
            fs::read_to_string(tree.join("src/a.txt")).unwrap(),
            "alpha v1\n"
        );
        assert!(!tree.join("planted.txt").exists());
        assert!(fs::symlink_metadata(tree.join(".swarm")).is_err());
        assert_eq!(
            fs::read_to_string(outside.join("precious.txt")).unwrap(),
            "precious\n"
        );
        assert_eq!(
            fs::read_to_string(tree.join("build/out.o")).unwrap(),
            "warm"
        );
        // A file nobody changed keeps its inode contents and mtime.
        assert_eq!(
            fs::symlink_metadata(tree.join("src/b.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            untouched.modified().unwrap()
        );
        assert_eq!(git_stdout(&tree, &["rev-parse", "HEAD"]).unwrap(), c3);
        assert!(git_stdout(&tree, &["status", "--porcelain"])
            .unwrap()
            .is_empty());
    }

    /// A `.coord-old` left by an interrupted reset holds the gate's objects:
    /// the next reset must move them back into the new Git directory, not
    /// delete them, whether or not an incomplete one was already there.
    #[test]
    fn reset_coord_git_recovers_objects_left_in_coord_old() {
        for fresh_git_dir in [false, true] {
            let tmp = TempDir::new("reset-recovers");
            let slot = tmp.0.join("slot");
            let git_dir = slot.join("coord.git");
            let old = slot.join(".coord-old");
            fs::create_dir_all(old.join("objects")).unwrap();
            fs::write(old.join("objects/marker"), "kept commit\n").unwrap();
            fs::write(old.join("index"), "index bytes").unwrap();
            if fresh_git_dir {
                git_checked(&slot, &["init", "--quiet", "--bare", "coord.git"]).unwrap();
            }

            reset_coord_git(&slot, &git_dir, true).unwrap();

            assert_eq!(
                fs::read_to_string(git_dir.join("objects/marker")).unwrap(),
                "kept commit\n",
                "fresh git dir: {fresh_git_dir}"
            );
            assert_eq!(
                fs::read_to_string(git_dir.join("index")).unwrap(),
                "index bytes",
                "fresh git dir: {fresh_git_dir}"
            );
            assert!(!old.exists(), "fresh git dir: {fresh_git_dir}");
            assert!(
                git_dir.join("HEAD").is_file(),
                "fresh git dir: {fresh_git_dir}"
            );
        }
    }

    /// Without `keep_objects`, a leftover `.coord-old` is only removed: its
    /// objects are not carried into the new Git directory.
    #[test]
    fn reset_coord_git_without_keep_objects_removes_leftover_coord_old() {
        let tmp = TempDir::new("reset-no-keep");
        let slot = tmp.0.join("slot");
        let git_dir = slot.join("coord.git");
        let old = slot.join(".coord-old");
        fs::create_dir_all(old.join("objects")).unwrap();
        fs::write(old.join("objects/marker"), "stale\n").unwrap();

        reset_coord_git(&slot, &git_dir, false).unwrap();

        assert!(!old.exists());
        assert!(!git_dir.join("objects/marker").exists());
        assert!(git_dir.join("HEAD").is_file());
    }
}
