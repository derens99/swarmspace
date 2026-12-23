//! Best-effort file read-set tracing and deterministic `TraceLedger`.
//!
//! Records which repository-relative source files each `test_id` actually
//! read on a green execution, keyed by `(test_id, traced_inputs_merkle_sha256,
//! toolchain_fingerprint, env_fingerprint)`. Traces cannot establish complete
//! test discovery or prove that a test need not run.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
#[cfg(any(target_os = "macos", test))]
use std::process::Command;
#[cfg(target_os = "macos")]
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::json::json_escape;
use crate::json::{parse_json, JsonVal};
use crate::sha256::sha256_hex;
use crate::worker_git::open_tree;

const MAX_TRACED_FILE_BYTES: u64 = 16 * 1024 * 1024;
const TRACE_LEDGER_FILENAME: &str = "test-traces-v1.jsonl";

/// One recorded green test read-set entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TraceRecord {
    pub test_id: String,
    pub toolchain_fp: String,
    pub env_fp: String,
    /// Repo-relative path -> SHA-256 hex digest of the file contents when tested.
    pub inputs: BTreeMap<String, String>,
    pub merkle_sha256: String,
    pub passed: bool,
    pub updated_unix: u64,
}

impl TraceRecord {
    pub fn build(
        test_id: impl Into<String>,
        toolchain_fp: impl Into<String>,
        env_fp: impl Into<String>,
        inputs: BTreeMap<String, String>,
        passed: bool,
    ) -> Self {
        let merkle_sha256 = compute_merkle(&inputs);
        let updated_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        Self {
            test_id: test_id.into(),
            toolchain_fp: toolchain_fp.into(),
            env_fp: env_fp.into(),
            inputs,
            merkle_sha256,
            passed,
            updated_unix,
        }
    }
}

pub fn compute_merkle(inputs: &BTreeMap<String, String>) -> String {
    let mut payload = String::new();
    for (path, hash) in inputs {
        payload.push_str(path);
        payload.push(':');
        payload.push_str(hash);
        payload.push('\n');
    }
    sha256_hex(payload.as_bytes())
}

/// Persistent ledger mapping `(test_id, toolchain_fp, env_fp)` to its latest [`TraceRecord`].
#[derive(Debug, Clone, Default)]
pub struct TraceLedger {
    path: Option<PathBuf>,
    records: BTreeMap<(String, String, String), TraceRecord>,
}

/// Narrowing outcome for a candidate list of test IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NarrowedTracePlan {
    pub run_tests: Vec<String>,
    pub skipped_tests: Vec<String>,
    pub unchanged_count: usize,
}

impl TraceLedger {
    pub fn in_memory() -> Self {
        Self::default()
    }

    /// Open or initialize `test-traces-v1.jsonl` under `cache_root`.
    pub fn open(cache_root: &Path) -> io::Result<Self> {
        fs::create_dir_all(cache_root)?;
        let path = cache_root.join(TRACE_LEDGER_FILENAME);
        let mut records = BTreeMap::new();
        if let Ok(raw) = fs::read_to_string(&path) {
            for line in raw.lines() {
                if let Some(rec) = parse_trace_line(line) {
                    records.insert(
                        (
                            rec.test_id.clone(),
                            rec.toolchain_fp.clone(),
                            rec.env_fp.clone(),
                        ),
                        rec,
                    );
                }
            }
        }
        Ok(Self {
            path: Some(path),
            records,
        })
    }

    pub fn len(&self) -> usize {
        self.records.len()
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn get(&self, test_id: &str, toolchain_fp: &str, env_fp: &str) -> Option<&TraceRecord> {
        self.records.get(&(
            test_id.to_owned(),
            toolchain_fp.to_owned(),
            env_fp.to_owned(),
        ))
    }

    /// Record a traced test observation (computing SHA-256 hashes of `traced_paths`
    /// from `tree` via `open_tree`).
    pub fn record_from_tree(
        &mut self,
        tree: &Path,
        test_id: &str,
        traced_paths: &[String],
        toolchain_fp: &str,
        env_fp: &str,
        passed: bool,
    ) -> io::Result<TraceRecord> {
        let root = open_tree(tree)?;
        let mut inputs = BTreeMap::new();
        for rel in traced_paths {
            let Some(clean) = sanitize_repo_rel(rel) else {
                continue;
            };
            if let Ok(bytes) = root.read(&clean, MAX_TRACED_FILE_BYTES) {
                inputs.insert(clean, sha256_hex(&bytes));
            }
        }
        let rec = TraceRecord::build(test_id, toolchain_fp, env_fp, inputs, passed);
        self.insert(rec.clone());
        Ok(rec)
    }

    pub fn insert(&mut self, record: TraceRecord) {
        self.records.insert(
            (
                record.test_id.clone(),
                record.toolchain_fp.clone(),
                record.env_fp.clone(),
            ),
            record,
        );
    }

    /// Persist the ledger atomically (temp-file + rename).
    pub fn save(&self) -> io::Result<()> {
        let Some(ref path) = self.path else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut out = String::new();
        for rec in self.records.values() {
            out.push_str(&format_trace_line(rec));
            out.push('\n');
        }
        let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
        {
            let mut f = File::create(&tmp)?;
            f.write_all(out.as_bytes())?;
            f.sync_all()?;
        }
        fs::rename(&tmp, path)
    }

    /// True when `test_id` passed under the same `(toolchain_fp, env_fp)` and every
    /// file in its recorded `inputs` still exists in `tree` with the exact same hash.
    pub fn verify_unchanged(
        &self,
        tree: &Path,
        test_id: &str,
        toolchain_fp: &str,
        env_fp: &str,
    ) -> bool {
        let Some(rec) = self.get(test_id, toolchain_fp, env_fp) else {
            return false;
        };
        if !rec.passed || rec.inputs.is_empty() {
            return false;
        }
        let Ok(root) = open_tree(tree) else {
            return false;
        };
        let mut current = BTreeMap::new();
        for (rel, expected_hash) in &rec.inputs {
            let Ok(bytes) = root.read(rel.as_str(), MAX_TRACED_FILE_BYTES) else {
                return false;
            };
            let actual = sha256_hex(&bytes);
            if &actual != expected_hash {
                return false;
            }
            current.insert(rel.clone(), actual);
        }
        compute_merkle(&current) == rec.merkle_sha256
    }

    /// Partition `candidate_tests` into `run_tests` vs `skipped_tests` (exact unchanged inputs).
    pub fn narrow_tests(
        &self,
        tree: &Path,
        candidate_tests: &[String],
        toolchain_fp: &str,
        env_fp: &str,
    ) -> NarrowedTracePlan {
        let mut run_tests = Vec::new();
        let mut skipped_tests = Vec::new();
        for id in candidate_tests {
            if self.verify_unchanged(tree, id, toolchain_fp, env_fp) {
                skipped_tests.push(id.clone());
            } else {
                run_tests.push(id.clone());
            }
        }
        NarrowedTracePlan {
            unchanged_count: skipped_tests.len(),
            run_tests,
            skipped_tests,
        }
    }

    /// Return test IDs whose traced read-sets intersect `changed_files`, plus known IDs
    /// for callers building candidate lists when no test ID list was pre-enumerated.
    pub fn known_test_ids(&self, toolchain_fp: &str, env_fp: &str) -> Vec<String> {
        self.records
            .iter()
            .filter(|((_, tc, ef), _)| tc == toolchain_fp && ef == env_fp)
            .map(|((id, _, _), _)| id.clone())
            .collect()
    }

    pub fn affected_tests_for_changes(
        &self,
        changed_files: &[String],
        toolchain_fp: &str,
        env_fp: &str,
    ) -> Vec<String> {
        let changed: BTreeSet<String> = changed_files
            .iter()
            .filter_map(|p| sanitize_repo_rel(p))
            .collect();
        self.records
            .iter()
            .filter(|((_, tc, ef), _)| tc == toolchain_fp && ef == env_fp)
            .filter(|((_, _, _), rec)| rec.inputs.keys().any(|k| changed.contains(k)))
            .map(|((id, _, _), _)| id.clone())
            .collect()
    }
}

/// macOS SIP can remove DYLD_INSERT_LIBRARIES when starting /bin/sh.
/// Linux strace availability is informational. Neither proves trace coverage.
#[derive(Debug, Clone)]
pub struct FileAccessTracer {
    pub tree_root: PathBuf,
    pub log_path: PathBuf,
    pub macos_dylib: Option<PathBuf>,
    pub linux_strace: bool,
}

impl FileAccessTracer {
    /// Prepare tracing infrastructure inside `cache_root` and `log_path`.
    pub fn prepare(tree: &Path, cache_root: &Path, log_path: &Path) -> io::Result<Self> {
        let tree_root = tree.canonicalize().unwrap_or_else(|_| tree.to_path_buf());
        if let Some(parent) = log_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let _ = fs::remove_file(log_path);
        File::create(log_path)?;

        let macos_dylib = ensure_macos_interpose_dylib(cache_root);
        let linux_strace = has_linux_strace();

        Ok(Self {
            tree_root,
            log_path: log_path.to_path_buf(),
            macos_dylib,
            linux_strace,
        })
    }

    /// Environment pairs configuring OS + Python file-open tracing for child test processes.
    pub fn env_vars(&self, scratch_dir: &Path) -> Vec<(String, String)> {
        let mut envs = Vec::new();
        envs.push((
            "SWARM_TRACE_ROOT".to_owned(),
            self.tree_root.to_string_lossy().into_owned(),
        ));
        envs.push((
            "SWARM_TRACE_LOG".to_owned(),
            self.log_path.to_string_lossy().into_owned(),
        ));
        if let Some(ref dylib) = self.macos_dylib {
            if trusted_interposer(dylib) {
                envs.push((
                    "DYLD_INSERT_LIBRARIES".to_owned(),
                    dylib.to_string_lossy().into_owned(),
                ));
            }
        }
        if let Ok(py_hook_dir) = install_python_trace_hook(scratch_dir) {
            let existing = std::env::var("PYTHONPATH").unwrap_or_default();
            let combined = if existing.is_empty() {
                format!("{}:.", py_hook_dir.display())
            } else {
                format!("{}:{existing}", py_hook_dir.display())
            };
            envs.push(("PYTHONPATH".to_owned(), combined));
        }
        envs
    }

    /// Read traced repo-relative file paths from the OS trace log, Cargo `.d`
    /// dep-info files, and Python hooks, deduplicated and filtered to tracked/real files.
    pub fn collect_reads(&self) -> Vec<String> {
        let mut reads = BTreeSet::new();
        if let Ok(bytes) = swarm_workspace::nofollow::read_no_follow(&self.log_path, 16 << 20) {
            let raw = String::from_utf8_lossy(&bytes);
            for line in raw.lines() {
                let candidate = extract_traced_path(line);
                if let Some(rel) = normalize_to_tree_rel(&self.tree_root, candidate) {
                    reads.insert(rel);
                }
            }
        }
        for rel in collect_cargo_dep_info_reads(&self.tree_root) {
            reads.insert(rel);
        }
        reads.into_iter().collect()
    }
}

fn extract_traced_path(line: &str) -> &str {
    let t = line.trim();
    // Handle `strace` lines like `openat(AT_FDCWD, "/path/to/file.py", O_RDONLY) = 3`
    if t.contains("open") && t.contains('"') {
        if let Some(start) = t.find('"') {
            let rest = &t[start + 1..];
            if let Some(end) = rest.find('"') {
                return &rest[..end];
            }
        }
    }
    t
}

/// Normalize an absolute or repo-relative path to a clean repo-relative path under `tree_root`.
pub fn normalize_to_tree_rel(tree_root: &Path, raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rel_str = if Path::new(trimmed).is_absolute() {
        let p = Path::new(trimmed);
        if let Ok(stripped) = p.strip_prefix(tree_root) {
            stripped.to_string_lossy().into_owned()
        } else if let Ok(canon) = p.canonicalize() {
            canon
                .strip_prefix(tree_root)
                .ok()?
                .to_string_lossy()
                .into_owned()
        } else {
            return None;
        }
    } else {
        trimmed.to_owned()
    };
    sanitize_repo_rel(&rel_str)
}

fn sanitize_repo_rel(raw: &str) -> Option<String> {
    let mut parts = Vec::new();
    let normalized = raw.trim().replace('\\', "/");
    for part in normalized.split('/') {
        match part {
            "" | "." => {}
            ".." => return None,
            p => parts.push(p),
        }
    }
    if parts.is_empty() {
        return None;
    }
    if matches!(
        parts[0],
        ".git" | ".swarm" | "target" | "node_modules" | "__pycache__" | ".pytest_cache"
    ) {
        return None;
    }
    let rel = parts.join("/");
    if rel.contains("__pycache__/") || rel.ends_with(".pyc") {
        return None;
    }
    Some(rel)
}

/// Parse Cargo/rustc `target/**/deps/*.d` dependency files to obtain exact source read-sets.
pub fn collect_cargo_dep_info_reads(tree_root: &Path) -> Vec<String> {
    let Ok(root) = open_tree(tree_root) else {
        return Vec::new();
    };
    let mut reads = BTreeSet::new();
    collect_dep_files(&root, Path::new("target/debug/deps"), tree_root, &mut reads);
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR").filter(|p| !p.is_empty()) {
        let target = tree_root.join(target);
        if let Ok(relative) = target.strip_prefix(tree_root) {
            collect_dep_files(&root, &relative.join("debug/deps"), tree_root, &mut reads);
        } else if let Ok(derived) = open_tree(&target) {
            collect_dep_files(&derived, Path::new("debug/deps"), tree_root, &mut reads);
        }
    }
    reads.into_iter().collect()
}

fn collect_dep_files(
    root: &crate::worker_git::TreeRoot,
    dir: &Path,
    tree_root: &Path,
    reads: &mut BTreeSet<String>,
) {
    for name in root.list_dir(dir).unwrap_or_default().into_iter().take(256) {
        let path = dir.join(name);
        if path.extension().is_none_or(|e| e != "d") {
            continue;
        }
        let Ok(bytes) = root.read(&path, 1 << 20) else {
            continue;
        };
        let content = String::from_utf8_lossy(&bytes);
        for line in content.lines() {
            let line = line.trim().trim_end_matches('\\').trim();
            if let Some((_, rhs)) = line.split_once(':') {
                for tok in rhs.split_whitespace() {
                    if let Some(rel) = normalize_to_tree_rel(tree_root, tok) {
                        reads.insert(rel);
                    }
                }
            } else {
                for tok in line.split_whitespace() {
                    if let Some(rel) = normalize_to_tree_rel(tree_root, tok) {
                        reads.insert(rel);
                    }
                }
            }
        }
    }
}

/// Install a pure-Python `sitecustomize.py` hook that records file reads & imports
/// into `$SWARM_TRACE_LOG` when present, plus optional unittest `$SWARM_TEST_MANIFEST`
/// emission when configured.
pub fn install_python_trace_hook(hook_dir: &Path) -> io::Result<PathBuf> {
    let dir = hook_dir.join("swarm_py_hooks");
    fs::create_dir_all(&dir)?;
    let hook = dir.join("sitecustomize.py");
    if !hook.exists() {
        let script = r#"import builtins, io, json, os, sys

_log_path = os.environ.get("SWARM_TRACE_LOG")
_trace_root = os.environ.get("SWARM_TRACE_ROOT")

def _record_path(p):
    if not _log_path or not _trace_root:
        return
    try:
        ap = os.path.abspath(os.fspath(p))
        if ap == _trace_root or ap.startswith(_trace_root + os.sep):
            with _orig_open(_log_path, "a", encoding="utf-8") as lf:
                lf.write(ap + "\n")
    except Exception:
        pass

_orig_open = builtins.open

def _traced_open(file, mode="r", *args, **kwargs):
    if isinstance(file, (str, bytes, os.PathLike)) and ("r" in mode or "+" in mode or mode == "r"):
        _record_path(file)
    return _orig_open(file, mode, *args, **kwargs)

if _log_path and _trace_root:
    builtins.open = _traced_open
    io.open = _traced_open
    class _ImportRecorder:
        def find_spec(self, fullname, path=None, target=None):
            for base in sys.path if path is None else path:
                if not isinstance(base, str):
                    continue
                stem = os.path.join(base, fullname.rsplit(".", 1)[-1])
                for cand in (stem + ".py", os.path.join(stem, "__init__.py")):
                    if os.path.isfile(cand):
                        _record_path(cand)
            return None
    sys.meta_path.insert(0, _ImportRecorder())

_manifest = os.environ.get("SWARM_TEST_MANIFEST")
if _manifest and os.environ.get("SWARM_AUTO_UNITTEST_MANIFEST") == "1":
    try:
        import unittest
        class _SwarmResult(unittest.TextTestResult):
            def _emit(self, test, status):
                try:
                    tid = test.id()
                    with _orig_open(_manifest, "a", encoding="utf-8") as mf:
                        mf.write(json.dumps({"id": tid, "outcome": status}) + "\n")
                except Exception:
                    pass
            def addSuccess(self, test):
                self._emit(test, "passed")
                super().addSuccess(test)
            def addFailure(self, test, err):
                self._emit(test, "failed")
                super().addFailure(test, err)
            def addError(self, test, err):
                self._emit(test, "failed")
                super().addError(test, err)
            def addSkip(self, test, reason):
                self._emit(test, "skipped")
                super().addSkip(test, reason)
        unittest.TextTestRunner.resultclass = _SwarmResult
    except Exception:
        pass
"#;
        let mut f = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&hook)?;
        f.write_all(script.as_bytes())?;
    }
    Ok(dir)
}

#[cfg(target_os = "macos")]
static INTERPOSERS: std::sync::Mutex<BTreeMap<PathBuf, String>> =
    std::sync::Mutex::new(BTreeMap::new());

#[cfg(target_os = "macos")]
fn interposer_digest(path: &Path) -> Option<String> {
    let bytes = swarm_workspace::nofollow::read_no_follow(path, 4 << 20).ok()?;
    Some(sha256_hex(&bytes))
}

/// Only this process's own compiler output is trusted. An adjacent checksum
/// in a previously writable cache would be just as untrusted as the library.
#[cfg(target_os = "macos")]
fn trusted_interposer(path: &Path) -> bool {
    INTERPOSERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(path)
        .is_some_and(|digest| interposer_digest(path).as_ref() == Some(digest))
}

#[cfg(not(target_os = "macos"))]
fn trusted_interposer(_: &Path) -> bool {
    false
}

#[cfg(target_os = "macos")]
fn ensure_macos_interpose_dylib(cache_root: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::DirBuilderExt;
    let dir = cache_root.join("trace-v1");
    let dylib = dir.join("libswarm_fs_trace.dylib");
    let mut known = INTERPOSERS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(expected) = known.get(&dylib) {
        return (interposer_digest(&dylib).as_ref() == Some(expected)).then_some(dylib);
    }
    if !Path::new("/usr/bin/cc").is_file() {
        return None;
    }
    fs::create_dir_all(cache_root).ok()?;
    if !fs::symlink_metadata(cache_root).ok()?.is_dir() {
        return None;
    }
    if let Err(err) = fs::DirBuilder::new().mode(0o700).create(&dir) {
        if err.kind() != io::ErrorKind::AlreadyExists || !fs::symlink_metadata(&dir).ok()?.is_dir()
        {
            return None;
        }
    }
    let c_src = r#"
#include <fcntl.h>
#include <stdarg.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>
#include <limits.h>

static void swarm_log_open(const char *path) {
    if (!path || path[0] == '\0') return;
    const char *logp = getenv("SWARM_TRACE_LOG");
    const char *root = getenv("SWARM_TRACE_ROOT");
    if (!logp || !root) return;
    if (strcmp(path, logp) == 0) return;
    size_t rlen = strlen(root);
    if (path[0] == '/') {
        if (strncmp(path, root, rlen) != 0) return;
    }
    int fd = open(logp, O_WRONLY | O_APPEND | O_CREAT, 0600);
    if (fd >= 0) {
        char buf[PATH_MAX + 2];
        size_t len = strlen(path);
        if (len < sizeof(buf) - 2) {
            memcpy(buf, path, len);
            buf[len] = '\n';
            (void)write(fd, buf, len + 1);
        }
        close(fd);
    }
}

static int my_open(const char *path, int oflag, ...) {
    mode_t mode = 0;
    if (oflag & O_CREAT) {
        va_list ap;
        va_start(ap, oflag);
        mode = (mode_t)va_arg(ap, int);
        va_end(ap);
    }
    swarm_log_open(path);
    return (oflag & O_CREAT) ? open(path, oflag, mode) : open(path, oflag);
}

static int my_openat(int fd, const char *path, int oflag, ...) {
    mode_t mode = 0;
    if (oflag & O_CREAT) {
        va_list ap;
        va_start(ap, oflag);
        mode = (mode_t)va_arg(ap, int);
        va_end(ap);
    }
    swarm_log_open(path);
    return (oflag & O_CREAT) ? openat(fd, path, oflag, mode) : openat(fd, path, oflag);
}

typedef struct { const void *rep; const void *orig; } interpose_t;
__attribute__((used, section("__DATA,__interpose")))
static const interpose_t interposes[] = {
    { (const void *)my_open, (const void *)open },
    { (const void *)my_openat, (const void *)openat },
};
"#;
    let staging = dir.join(format!("build-{}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&staging).ok()?;
    let tmp = staging.join("interposer.dylib");
    // A system shell can be arm64e even when swarm itself is arm64.
    // Clang reads stdin only once, so each architecture needs the same file.
    let source = staging.join("interposer.c");
    let result = (|| {
        fs::File::create_new(&source)
            .ok()?
            .write_all(c_src.as_bytes())
            .ok()?;
        Command::new("/usr/bin/cc")
            .args([
                "-dynamiclib",
                "-O2",
                "-arch",
                "arm64",
                "-arch",
                "arm64e",
                "-arch",
                "x86_64",
            ])
            .arg(&source)
            .arg("-o")
            .arg(&tmp)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .ok()?
            .success()
            .then_some(())?;
        let digest = interposer_digest(&tmp)?;
        fs::rename(&tmp, &dylib).ok()?;
        known.insert(dylib.clone(), digest);
        Some(dylib)
    })();
    let _ = fs::remove_file(&tmp);
    let _ = fs::remove_file(&source);
    let _ = fs::remove_dir(staging);
    result
}

#[cfg(not(target_os = "macos"))]
fn ensure_macos_interpose_dylib(_cache_root: &Path) -> Option<PathBuf> {
    None
}

#[cfg(target_os = "linux")]
fn has_linux_strace() -> bool {
    crate::runner::find_on_path("strace", std::env::var_os("PATH").as_deref()).is_some()
}

#[cfg(not(target_os = "linux"))]
fn has_linux_strace() -> bool {
    false
}

fn format_trace_line(rec: &TraceRecord) -> String {
    let inputs: Vec<String> = rec
        .inputs
        .iter()
        .map(|(k, v)| format!("\"{}\":\"{}\"", json_escape(k), json_escape(v)))
        .collect();
    format!(
        "{{\"test_id\":\"{}\",\"toolchain_fp\":\"{}\",\"env_fp\":\"{}\",\"merkle_sha256\":\"{}\",\"passed\":{},\"updated_unix\":{},\"inputs\":{{{}}}}}",
        json_escape(&rec.test_id),
        json_escape(&rec.toolchain_fp),
        json_escape(&rec.env_fp),
        json_escape(&rec.merkle_sha256),
        rec.passed,
        rec.updated_unix,
        inputs.join(","),
    )
}

fn parse_trace_line(line: &str) -> Option<TraceRecord> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let val = parse_json(trimmed).ok()?;
    let test_id = val.get("test_id")?.as_str()?.to_owned();
    let toolchain_fp = val
        .get("toolchain_fp")
        .and_then(JsonVal::as_str)
        .unwrap_or("")
        .to_owned();
    let env_fp = val
        .get("env_fp")
        .and_then(JsonVal::as_str)
        .unwrap_or("")
        .to_owned();
    let passed = val
        .get("passed")
        .and_then(JsonVal::as_bool)
        .unwrap_or(false);
    let updated_unix = val
        .get("updated_unix")
        .and_then(JsonVal::as_u64)
        .unwrap_or(0);
    let mut inputs = BTreeMap::new();
    if let Some(JsonVal::Obj(map)) = val.get("inputs") {
        for (k, v) in map {
            if let Some(h) = v.as_str() {
                inputs.insert(k.clone(), h.to_owned());
            }
        }
    }
    let merkle_sha256 = compute_merkle(&inputs);
    Some(TraceRecord {
        test_id,
        toolchain_fp,
        env_fp,
        inputs,
        merkle_sha256,
        passed,
        updated_unix,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_ledger_narrows_unchanged_tests_tenfold_and_invalidates_on_edit_or_env_change() {
        let dir = env_temp("ledger");
        let tree = dir.join("tree");
        let cache = dir.join("cache");
        fs::create_dir_all(tree.join("src")).unwrap();

        let mut test_ids = Vec::new();
        let mut ledger = TraceLedger::open(&cache).unwrap();
        for i in 0..12 {
            let rel = format!("src/mod_{i:02}.rs");
            fs::write(tree.join(&rel), format!("pub fn f{i}() -> i32 {{ {i} }}\n")).unwrap();
            let id = format!("mod_{i:02}::test_f{i}");
            ledger
                .record_from_tree(&tree, &id, &[rel], "rustc-1.87.0", "env-default", true)
                .unwrap();
            test_ids.push(id);
        }
        ledger.save().unwrap();

        // Reload from disk.
        let reloaded = TraceLedger::open(&cache).unwrap();
        assert_eq!(reloaded.len(), 12);

        // Mutate just 1 of the 12 modules: 11 should be skipped (>10x reduction), only 1 runs!
        fs::write(tree.join("src/mod_05.rs"), "pub fn f5() -> i32 { 999 }\n").unwrap();
        let plan = reloaded.narrow_tests(&tree, &test_ids, "rustc-1.87.0", "env-default");
        assert_eq!(plan.run_tests, vec!["mod_05::test_f5"]);
        assert_eq!(plan.skipped_tests.len(), 11);

        // Different toolchain or env fingerprint must never reuse stale trace!
        let env_changed = reloaded.narrow_tests(&tree, &test_ids, "rustc-1.87.0", "env-prod");
        assert_eq!(env_changed.run_tests.len(), 12);
        assert_eq!(env_changed.skipped_tests.len(), 0);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn trace_library_supports_system_shells_and_native_tools() {
        let dir = env_temp("architectures");
        let dylib = ensure_macos_interpose_dylib(&dir).unwrap();
        for arch in ["arm64", "arm64e", "x86_64"] {
            let symbols = Command::new("/usr/bin/nm")
                .args(["-arch", arch])
                .arg(&dylib)
                .output()
                .unwrap();
            assert!(symbols.status.success());
            assert!(
                String::from_utf8_lossy(&symbols.stdout).contains("my_open"),
                "{arch}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn cached_interposer_requires_a_process_local_checksum() {
        let dir = env_temp("digest");
        let path = dir.join("interposer.dylib");
        fs::write(&path, b"first").unwrap();
        assert!(!trusted_interposer(&path));
        INTERPOSERS
            .lock()
            .unwrap()
            .insert(path.clone(), interposer_digest(&path).unwrap());
        assert!(trusted_interposer(&path));
        fs::write(&path, b"changed").unwrap();
        assert!(!trusted_interposer(&path));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn python_hook_and_cargo_dep_info_collect_exact_reads() {
        let dir = env_temp("hooks");
        let tree = dir.join("tree");
        let scratch = dir.join("scratch");
        fs::create_dir_all(tree.join("pkg")).unwrap();
        fs::create_dir_all(tree.join("target/debug/deps")).unwrap();
        fs::write(tree.join("pkg/data.txt"), "hello\n").unwrap();
        fs::write(tree.join("top_module.py"), "VALUE = 1\n").unwrap();
        fs::write(tree.join("src_a.rs"), "fn a() {}\n").unwrap();
        fs::write(
            tree.join("target/debug/deps/crate_a.d"),
            format!("target/debug/deps/crate_a: {}/src_a.rs\n", tree.display()),
        )
        .unwrap();

        let log_path = scratch.join("trace.log");
        let tracer = FileAccessTracer::prepare(&tree, &dir.join("cache"), &log_path).unwrap();
        let envs = tracer.env_vars(&scratch);
        let mut cmd = Command::new("python3");
        cmd.current_dir(&tree).args([
            "-c",
            "import top_module, pathlib; pathlib.Path('pkg/data.txt').read_text()",
        ]);
        for (k, v) in envs {
            cmd.env(k, v);
        }
        let status = cmd.status();
        if status.is_ok_and(|s| s.success()) {
            let reads = tracer.collect_reads();
            assert!(reads.contains(&"top_module.py".to_owned()), "{reads:?}");
            assert!(
                reads.contains(&"pkg/data.txt".to_owned()),
                "expected traced python read in {reads:?}"
            );
            assert!(
                reads.contains(&"src_a.rs".to_owned()),
                "expected traced cargo .d read in {reads:?}"
            );
        } else {
            let reads = collect_cargo_dep_info_reads(&tree);
            assert!(reads.contains(&"src_a.rs".to_owned()));
        }

        let _ = fs::remove_dir_all(&dir);
    }

    fn env_temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "swarm-trace-test-{}-{}-{label}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }
}
