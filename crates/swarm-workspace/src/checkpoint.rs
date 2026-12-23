//! Immutable MVCC copy-on-write build checkpoints.

use std::collections::BTreeSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::{clone_tree_full, invalid, require_directory, Strategy};

static STAGE_NONCE: AtomicU64 = AtomicU64::new(1);

fn next_nonce() -> u64 {
    STAGE_NONCE.fetch_add(1, Ordering::Relaxed)
}

/// Content-keyed store of immutable workspace/build checkpoints backed by O(1)
/// directory-level APFS CoW clones on macOS or mtime-preserving recursive copies.
#[derive(Debug, Clone)]
pub struct CheckpointStore {
    root: PathBuf,
    strategy: Strategy,
}

impl CheckpointStore {
    /// Creates a store rooted at `root` using an explicit clone/copy `strategy`.
    pub fn new(root: impl Into<PathBuf>, strategy: Strategy) -> Self {
        Self {
            root: root.into(),
            strategy,
        }
    }

    /// Creates a store rooted at `root`, automatically selecting [`Strategy::Apfs`]
    /// on macOS when supported and [`Strategy::Copy`] otherwise.
    pub fn auto(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        let strategy = auto_strategy(&root);
        Self { root, strategy }
    }

    /// Returns the store root directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Returns the cloning strategy used by this store.
    pub fn strategy(&self) -> Strategy {
        self.strategy
    }

    /// Returns the on-disk path for checkpoint `key`.
    pub fn checkpoint_path(&self, key: &str) -> io::Result<PathBuf> {
        let sanitized = sanitize_key(key)?;
        Ok(self.root.join(sanitized))
    }

    /// Lists published checkpoint directory names currently stored under `root`, sorted.
    pub fn list_checkpoints(&self) -> io::Result<Vec<String>> {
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
            if name.starts_with('.') {
                continue;
            }
            if fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_dir()) {
                names.insert(name);
            }
        }
        Ok(names.into_iter().collect())
    }

    /// Atomically publishes an immutable snapshot of `src_tree` (including build
    /// artifacts such as `target/`) under `<root>/<sanitized_key>`.
    ///
    /// If the checkpoint already exists, returns its path immediately without
    /// modifying the published snapshot.
    pub fn publish_checkpoint(&self, key: &str, src_tree: &Path) -> io::Result<PathBuf> {
        let sanitized = sanitize_key(key)?;
        require_directory(src_tree)?;
        fs::create_dir_all(&self.root)?;

        let final_path = self.root.join(&sanitized);
        if fs::symlink_metadata(&final_path).is_ok_and(|m| m.is_dir()) {
            return Ok(final_path);
        }

        let stage_path = self.root.join(format!(
            ".tmp-{sanitized}-{}-{}",
            std::process::id(),
            next_nonce()
        ));

        let clone_strategy = match self.strategy {
            Strategy::Apfs => Strategy::Apfs,
            Strategy::Copy | Strategy::Overlay | Strategy::Lazy => Strategy::Copy,
        };

        if let Err(err) = clone_tree_full(src_tree, &stage_path, clone_strategy) {
            let _ = fs::remove_dir_all(&stage_path);
            return Err(err);
        }

        match fs::rename(&stage_path, &final_path) {
            Ok(()) => Ok(final_path),
            Err(err) => {
                // Another publisher may have raced and published the same immutable key.
                let _ = fs::remove_dir_all(&stage_path);
                if fs::symlink_metadata(&final_path).is_ok_and(|m| m.is_dir()) {
                    Ok(final_path)
                } else {
                    Err(err)
                }
            }
        }
    }

    /// Clones published checkpoint `key` into `dst`, preserving file mtimes so
    /// Cargo fingerprints stay warm.
    pub fn clone_checkout(&self, key: &str, dst: &Path) -> io::Result<()> {
        let sanitized = sanitize_key(key)?;
        let src = self.root.join(&sanitized);
        require_directory(&src)?;

        match fs::symlink_metadata(dst) {
            Ok(meta) if meta.is_dir() => {
                if fs::read_dir(dst)?.next().is_some() {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        format!("destination directory is not empty: {}", dst.display()),
                    ));
                }
                fs::remove_dir(dst)?;
            }
            Ok(_) => {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("destination already exists: {}", dst.display()),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }

        if let Some(parent) = dst.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let clone_strategy = match self.strategy {
            Strategy::Apfs => Strategy::Apfs,
            Strategy::Copy | Strategy::Overlay | Strategy::Lazy => Strategy::Copy,
        };

        if let Err(err) = clone_tree_full(&src, dst, clone_strategy) {
            let _ = fs::remove_dir_all(dst);
            return Err(err);
        }
        Ok(())
    }

    /// Removes a failed or finished checkout without touching any stored checkpoint.
    pub fn discard_checkout(path: &Path) -> io::Result<()> {
        match fs::symlink_metadata(path) {
            Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => fs::remove_file(path),
            Ok(_) => fs::remove_dir_all(path),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }

    /// Garbage-collects all published checkpoints except those matching `keep_keys`.
    pub fn prune_except(&self, keep_keys: &[&str]) -> io::Result<()> {
        let mut keep = BTreeSet::new();
        for key in keep_keys {
            keep.insert(sanitize_key(key)?);
        }

        let entries = match fs::read_dir(&self.root) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };

        for entry in entries {
            let entry = entry?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            // Leave in-flight staging directories alone.
            if name.starts_with(".tmp-") {
                continue;
            }
            if keep.contains(&name) {
                continue;
            }
            let path = entry.path();
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => match fs::remove_dir_all(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                },
                Ok(_) => match fs::remove_file(&path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                },
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Longest encoded checkpoint directory name in bytes. Staging names add a
/// `.tmp-` prefix and a pid/nonce suffix, which stays within 255 bytes.
const MAX_CHECKPOINT_NAME: usize = 200;

/// Maps a checkpoint key to a directory name. The mapping is injective: ASCII
/// letters, digits, `-` and `.` (not leading) pass through, and every other byte,
/// including `_` and `%`, becomes `%XX`. Keys that would encode to more than
/// [`MAX_CHECKPOINT_NAME`] bytes are rejected, never truncated.
fn sanitize_key(key: &str) -> io::Result<String> {
    if key.trim().is_empty() || key == "." || key == ".." {
        return Err(invalid("checkpoint key must be a non-empty identifier"));
    }
    let mut name = String::with_capacity(key.len());
    for (index, byte) in key.bytes().enumerate() {
        if byte.is_ascii_alphanumeric() || byte == b'-' || (byte == b'.' && index > 0) {
            name.push(char::from(byte));
        } else {
            name.push_str(&format!("%{byte:02X}"));
        }
    }
    if name.len() > MAX_CHECKPOINT_NAME {
        return Err(invalid(&format!(
            "checkpoint key {key:?} encodes to {} bytes, over the {MAX_CHECKPOINT_NAME}-byte limit",
            name.len()
        )));
    }
    Ok(name)
}

#[cfg(target_os = "macos")]
fn auto_strategy(root: &Path) -> Strategy {
    if root.is_dir() {
        let nonce = next_nonce();
        let pid = std::process::id();
        let src = root.join(format!(".apfs-probe-src-{pid}-{nonce}"));
        let dst = root.join(format!(".apfs-probe-dst-{pid}-{nonce}"));
        let supported = fs::File::create(&src)
            .and_then(|_| crate::clonefile_raw(&src, &dst))
            .is_ok();
        let _ = fs::remove_file(&dst);
        let _ = fs::remove_file(&src);
        if supported {
            Strategy::Apfs
        } else {
            Strategy::Copy
        }
    } else {
        Strategy::Apfs
    }
}

#[cfg(not(target_os = "macos"))]
fn auto_strategy(_root: &Path) -> Strategy {
    Strategy::Copy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let p = std::env::temp_dir().join(format!("swarm-ckpt-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&p);
        p
    }

    #[test]
    fn checkpoint_keys_that_differ_by_escaped_characters_do_not_alias() {
        let root = tmp("alias");
        let src1 = root.join("src1");
        let src2 = root.join("src2");
        fs::create_dir_all(&src1).unwrap();
        fs::create_dir_all(&src2).unwrap();
        fs::write(src1.join("tree.txt"), "first").unwrap();
        fs::write(src2.join("tree.txt"), "second").unwrap();

        let store = CheckpointStore::new(root.join("store"), Strategy::Copy);
        let slash = store.publish_checkpoint("feature/x", &src1).unwrap();
        let underscore = store.publish_checkpoint("feature_x", &src2).unwrap();
        assert_ne!(slash, underscore);

        let out1 = root.join("out1");
        let out2 = root.join("out2");
        store.clone_checkout("feature/x", &out1).unwrap();
        store.clone_checkout("feature_x", &out2).unwrap();
        assert_eq!(fs::read_to_string(out1.join("tree.txt")).unwrap(), "first");
        assert_eq!(fs::read_to_string(out2.join("tree.txt")).unwrap(), "second");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn unusual_checkpoint_keys_map_to_safe_distinct_names() {
        let keys = [
            ".hidden",
            "a/b",
            "caf\u{e9}",
            "100%",
            "a_b",
            "a%5Fb",
            "a..b",
        ];
        let mut names = BTreeSet::new();
        for key in keys {
            let name = sanitize_key(key).unwrap();
            assert!(name != "." && name != "..", "{key:?} gave {name:?}");
            assert!(!name.starts_with('.'), "{key:?} gave leading dot {name:?}");
            assert!(!name.contains('/') && !name.contains('\0'), "{name:?}");
            assert!(names.insert(name), "{key:?} collides with another key");
        }
        assert_eq!(sanitize_key(".hidden").unwrap(), "%2Ehidden");
        assert_eq!(sanitize_key("a/b").unwrap(), "a%2Fb");
        assert_eq!(sanitize_key("100%").unwrap(), "100%25");
        assert_eq!(sanitize_key("a-b.c").unwrap(), "a-b.c");
    }

    #[test]
    fn over_long_checkpoint_key_is_an_error_naming_the_key() {
        let key = "k".repeat(MAX_CHECKPOINT_NAME);
        assert_eq!(sanitize_key(&key).unwrap().len(), MAX_CHECKPOINT_NAME);

        let long = "x/".repeat(MAX_CHECKPOINT_NAME);
        let err = sanitize_key(&long).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains(&format!("{long:?}")), "{err}");
        assert!(err.to_string().contains("encodes to"), "{err}");
    }
}
