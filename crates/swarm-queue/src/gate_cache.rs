//! Content-addressed cache of gate verdicts.
//!
//! A gate run is identified by the tree it tested, the command it ran and the
//! cone of paths it covered. Each verdict is stored in its own file,
//! `<dir>/entries/<digest>.tsv`, published by renaming a finished temp file so
//! concurrent gate lanes never observe a partial write.
//!
//! Entries persist on disk. [`GateCacheStats`] counts only the lookups made
//! through one [`GateCache`] value and starts at zero on every open.

use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::sha256::sha256_hex;
use crate::test_manifest::{ManifestFormat, TestId, TestManifest, TestOutcome, TestRecord};

/// Upper bound, in bytes, on [`GateCacheEntry::log_excerpt`].
pub(crate) const MAX_LOG_EXCERPT: usize = 4 * 1024;
/// Age, in seconds, after which a stored failing verdict is a miss. A failure
/// can come from a transient cause (a network fetch, a port in use, a full
/// disk), so it is re-run after an hour instead of being replayed to every
/// later run or resume. Passing verdicts never expire.
const FAILED_VERDICT_MAX_AGE_S: u64 = 60 * 60;
/// Verdict-only format, used by callers without a test manifest.
const HEADER: &str = "gate-cache\t2";
/// Test-gate format, which records the full manifest or its absence.
const TEST_HEADER: &str = "gate-cache\t4";
const ENTRY_EXT: &str = "tsv";
const TEMP_EXT: &str = "tmp";

/// Default persistent gate-verdict cache directory for `repo_id`:
/// `~/.swarm/cache/<repo-id>/gate-verdicts` (or `$SWARM_HOME/cache/<repo-id>/gate-verdicts`).
pub fn default_persistent_cache_dir(repo_id: &str) -> PathBuf {
    swarm_workspace::SlotPool::default_cache_root(repo_id).join("gate-verdicts")
}

/// Backwards-compatible 3-field gate cache key (delegates to [`GateCacheKeyV2`]
/// with empty `tier` and `toolchain_fingerprint`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GateCacheKey {
    /// Git tree object id of the tested content.
    pub tree_hash: String,
    /// The gate command.
    pub test_cmd: String,
    /// Sorted touched/read paths, or empty for a full gate.
    pub cone_fingerprint: String,
}

impl GateCacheKey {
    /// Lowercase hex SHA-256 matching its v2 representation.
    pub fn digest(&self) -> String {
        self.to_v2("", "").digest()
    }

    /// Promote this key into a full [`GateCacheKeyV2`] with explicit tier and toolchain.
    pub fn to_v2(
        &self,
        tier: impl Into<String>,
        toolchain_fingerprint: impl Into<String>,
    ) -> GateCacheKeyV2 {
        GateCacheKeyV2 {
            tree_hash: self.tree_hash.clone(),
            test_cmd: self.test_cmd.clone(),
            tier: tier.into(),
            cone_fingerprint: self.cone_fingerprint.clone(),
            toolchain_fingerprint: toolchain_fingerprint.into(),
        }
    }
}

/// Full v2 gate cache key incorporating gate tier and toolchain fingerprint so
/// Xcode/Rust upgrades and fast-vs-full tiers never collide.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GateCacheKeyV2 {
    /// Git tree object id of the tested content.
    pub tree_hash: String,
    /// The gate command.
    pub test_cmd: String,
    /// Gate tier (`"baseline"`, `"fast"`, `"full"`, `"train"`, or `""`).
    pub tier: String,
    /// Sorted changed paths for fast tier, or empty for full tier (no `base_sha`).
    pub cone_fingerprint: String,
    /// Toolchain version fingerprint (e.g. `"xcode-16.2"`, `"rustc-1.87.0"`).
    pub toolchain_fingerprint: String,
}

impl GateCacheKeyV2 {
    pub fn new(
        tree_hash: impl Into<String>,
        test_cmd: impl Into<String>,
        tier: impl Into<String>,
        cone_fingerprint: impl Into<String>,
        toolchain_fingerprint: impl Into<String>,
    ) -> Self {
        Self {
            tree_hash: tree_hash.into(),
            test_cmd: test_cmd.into(),
            tier: tier.into(),
            cone_fingerprint: cone_fingerprint.into(),
            toolchain_fingerprint: toolchain_fingerprint.into(),
        }
    }

    /// Lowercase hex SHA-256 over all five fields with length-prefixed boundaries.
    pub fn digest(&self) -> String {
        let mut payload = b"gate-cache-v4\0".to_vec();
        for field in [
            &self.tree_hash,
            &self.test_cmd,
            &self.tier,
            &self.cone_fingerprint,
            &self.toolchain_fingerprint,
        ] {
            // Length prefixes keep field boundaries unambiguous.
            payload.extend_from_slice(&(field.len() as u64).to_be_bytes());
            payload.extend_from_slice(field.as_bytes());
        }
        sha256_hex(&payload)
    }
}

/// Include both declared tables even when a slot expansion shadows a value.
pub(crate) fn configured_fingerprint(
    toolchain: &str,
    config: Option<&crate::config::SwarmConfig>,
) -> String {
    let tables = config.map(|c| {
        (
            &c.repo.ecosystem,
            &c.repo.toolchain_fingerprint,
            &c.worker.env,
            &c.cache.env,
        )
    });
    sha256_hex(format!("{toolchain:?}:{tables:?}").as_bytes())
}

/// Ordered maps and escaped strings distinguish embedded separators. Only
/// the digest is persisted. Unreadable or oversized inputs disable reuse.
pub(crate) fn execution_fingerprint(
    toolchain: &str,
    env: Option<&std::collections::BTreeMap<String, String>>,
    extra_env: &[(&str, String)],
    ctx: &crate::process::RunContext,
    sidecars: &[crate::sidecar::SidecarSpec],
) -> Option<String> {
    let policy = ctx.gate_sandbox().map(|sb| sb.config);
    let mut payload = format!(
        "v4:{toolchain:?}:{env:?}:{extra_env:?}:{:?}:{policy:?}:{sidecars:?}",
        ctx.gate_wrapper()
    );
    for spec in sidecars {
        for path in [&spec.template, &spec.init_sql].into_iter().flatten() {
            let bytes = swarm_workspace::nofollow::read_no_follow(path, 64 * 1024 * 1024).ok()?;
            payload.push_str(&sha256_hex(&bytes));
        }
    }
    Some(sha256_hex(payload.as_bytes()))
}

/// A recorded gate verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct GateCacheEntry {
    pub passed: bool,
    pub exit_code: i32,
    /// How long the gate took when it actually ran.
    pub elapsed_s: f64,
    pub created_unix: u64,
    /// Gate output. Only the last 4 KB are stored.
    pub log_excerpt: String,
}

enum ManifestCapture {
    VerdictOnly,
    TestGate(Option<TestManifest>),
}

/// Lookup counters for one [`GateCache`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GateCacheStats {
    pub hits: u64,
    pub misses: u64,
    /// Total `elapsed_s` of the entries returned by hits.
    pub saved_s: f64,
}

/// A directory of gate verdicts, safe to share between threads and processes.
#[derive(Debug)]
pub struct GateCache {
    entries: PathBuf,
    stats: Mutex<GateCacheStats>,
}

impl GateCache {
    /// Best effort because concurrent runs may remove files as we scan.
    pub(crate) fn prune_on_startup(&self) {
        let _ = self.prune_older_than(Duration::from_secs(30 * 24 * 60 * 60));
    }

    /// Open the cache at `dir`, creating it if needed.
    pub fn open(dir: impl AsRef<Path>) -> io::Result<Self> {
        let entries = dir.as_ref().join("entries");
        fs::create_dir_all(&entries)?;
        Ok(Self {
            entries,
            stats: Mutex::new(GateCacheStats::default()),
        })
    }

    /// The verdict stored for `key`. An unreadable, v1, or malformed entry is a miss.
    pub fn lookup(&self, key: &GateCacheKey) -> Option<GateCacheEntry> {
        self.lookup_v2(&key.to_v2("", ""))
    }

    /// The verdict stored for a v2 `key`. An unreadable, v1, or malformed entry is a miss.
    pub fn lookup_v2(&self, key: &GateCacheKeyV2) -> Option<GateCacheEntry> {
        self.lookup_entry(key, |_, _| true).map(|(entry, _)| entry)
    }

    /// The verdict and manifest captured by a test gate. Older verdict-only
    /// entries cannot supply the manifest and count as misses.
    pub(crate) fn lookup_test(
        &self,
        key: &GateCacheKeyV2,
        allow_failed: bool,
    ) -> Option<(GateCacheEntry, Option<TestManifest>)> {
        let found = self.lookup_entry(key, |entry, capture| {
            (entry.passed || allow_failed) && matches!(capture, ManifestCapture::TestGate(_))
        })?;
        let (entry, ManifestCapture::TestGate(manifest)) = found else {
            return None;
        };
        Some((entry, manifest))
    }

    /// Shared by every lookup, so a stale failed verdict is a miss for all callers.
    fn lookup_entry(
        &self,
        key: &GateCacheKeyV2,
        usable: impl FnOnce(&GateCacheEntry, &ManifestCapture) -> bool,
    ) -> Option<(GateCacheEntry, ManifestCapture)> {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let found = crate::worker_git::read_file_no_follow(&self.entry_path_digest(&key.digest()))
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|text| decode(&text))
            .filter(|(entry, capture)| servable(entry, now) && usable(entry, capture));
        let mut stats = self.lock_stats();
        match found.as_ref() {
            Some((entry, _)) => {
                stats.hits += 1;
                stats.saved_s += entry.elapsed_s;
            }
            None => stats.misses += 1,
        }
        found
    }

    /// Atomically store `entry` under `key`, replacing any earlier verdict.
    ///
    /// Fails with `InvalidInput` if `elapsed_s` is negative or not finite.
    pub fn store(&self, key: &GateCacheKey, entry: &GateCacheEntry) -> io::Result<()> {
        self.store_v2(&key.to_v2("", ""), entry)
    }

    /// Atomically store `entry` under a v2 `key`, replacing any earlier verdict.
    ///
    /// Fails with `InvalidInput` if `elapsed_s` is negative or not finite.
    pub fn store_v2(&self, key: &GateCacheKeyV2, entry: &GateCacheEntry) -> io::Result<()> {
        self.store_encoded(key, entry.elapsed_s, encode_verdict(HEADER, entry))
    }

    /// Store the manifest and test verdict in the same atomic write.
    pub(crate) fn store_test(
        &self,
        key: &GateCacheKeyV2,
        entry: &GateCacheEntry,
        manifest: Option<&TestManifest>,
    ) -> io::Result<()> {
        let mut encoded = encode_verdict(TEST_HEADER, entry);
        match manifest {
            Some(manifest) => {
                let _ = writeln!(encoded, "manifest\t{}\t{}", manifest.format, manifest.len());
                for (id, record) in &manifest.entries {
                    let _ = writeln!(
                        encoded,
                        "{}\t{}\t{}\t{}\t{}",
                        escape(id.as_str()),
                        record.outcome,
                        record
                            .duration_ms
                            .map_or_else(String::new, |ms| ms.to_string()),
                        escape_optional(record.base_id.as_deref()),
                        escape_optional(record.file_hint.as_deref()),
                    );
                }
            }
            None => encoded.push_str("manifest\tnone\t0\n"),
        }
        self.store_encoded(key, entry.elapsed_s, encoded)
    }

    fn store_encoded(
        &self,
        key: &GateCacheKeyV2,
        elapsed_s: f64,
        encoded: String,
    ) -> io::Result<()> {
        if !valid_elapsed(elapsed_s) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "elapsed_s must be finite and non-negative",
            ));
        }
        static SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let temp = self.entries.join(format!(
            ".{}-{}-{nanos}.{TEMP_EXT}",
            std::process::id(),
            SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        let written = file
            .write_all(encoded.as_bytes())
            .and_then(|()| file.sync_all());
        drop(file);
        let published =
            written.and_then(|()| fs::rename(&temp, self.entry_path_digest(&key.digest())));
        if published.is_err() {
            let _ = fs::remove_file(&temp);
        }
        published
    }

    /// Lookup counters accumulated since this cache was opened.
    pub fn stats(&self) -> GateCacheStats {
        self.lock_stats().clone()
    }

    /// Remove entries older than `max_age` and return how many were removed.
    ///
    /// Age comes from `created_unix`, or from the file's modification time if
    /// the entry is malformed. Stale temp files left by interrupted writes are
    /// also removed, but not counted.
    pub fn prune_older_than(&self, max_age: Duration) -> io::Result<usize> {
        let now = SystemTime::now();
        let mut removed = 0;
        for item in fs::read_dir(&self.entries)? {
            let path = item?.path();
            let is_entry = match path.extension().and_then(|e| e.to_str()) {
                Some(ENTRY_EXT) => true,
                Some(TEMP_EXT) => false,
                _ => continue,
            };
            let created = is_entry
                .then(|| crate::worker_git::read_text_no_follow(&path).ok())
                .flatten()
                .and_then(|text| decode(&text))
                .and_then(|(entry, _)| {
                    UNIX_EPOCH.checked_add(Duration::from_secs(entry.created_unix))
                });
            let created = match created {
                Some(time) => time,
                None => match fs::symlink_metadata(&path).and_then(|m| m.modified()) {
                    Ok(time) => time,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                },
            };
            // A timestamp in the future counts as fresh.
            if !now.duration_since(created).is_ok_and(|age| age > max_age) {
                continue;
            }
            match fs::remove_file(&path) {
                Ok(()) => removed += usize::from(is_entry),
                // Another lane got there first.
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
        Ok(removed)
    }

    /// The tree object id of `rev` in `repo` (`git rev-parse <rev>^{tree}`).
    pub fn git_tree_hash(repo: &Path, rev: &str) -> io::Result<String> {
        // Through the hardened helper: `repo` is usually a checkout that
        // test code has run in, and Git must not read its `.git`.
        let output = crate::process::git_command(repo)
            .args(["rev-parse", "--verify", "--end-of-options"])
            .arg(format!("{rev}^{{tree}}"))
            .output()?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "git rev-parse {rev}^{{tree}} failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    }

    #[cfg(test)]
    fn entry_path(&self, key: &GateCacheKey) -> PathBuf {
        self.entry_path_digest(&key.digest())
    }

    fn entry_path_digest(&self, digest: &str) -> PathBuf {
        self.entries.join(format!("{digest}.{ENTRY_EXT}"))
    }

    fn lock_stats(&self) -> MutexGuard<'_, GateCacheStats> {
        // Counters stay usable even if another lane panicked while holding them.
        self.stats.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn valid_elapsed(seconds: f64) -> bool {
    seconds.is_finite() && seconds >= 0.0
}

/// Whether a stored verdict may answer a lookup at `now` (Unix seconds). A
/// passing verdict always may; a failing one only until it is older than
/// [`FAILED_VERDICT_MAX_AGE_S`]. A timestamp in the future counts as fresh.
fn servable(entry: &GateCacheEntry, now: u64) -> bool {
    entry.passed || now.saturating_sub(entry.created_unix) <= FAILED_VERDICT_MAX_AGE_S
}

/// The longest suffix of `log` that fits the limit; failures are reported last.
fn clip(log: &str) -> &str {
    let mut start = log.len().saturating_sub(MAX_LOG_EXCERPT);
    while !log.is_char_boundary(start) {
        start += 1;
    }
    &log[start..]
}

fn encode_verdict(header: &str, entry: &GateCacheEntry) -> String {
    format!(
        "{header}\npassed\t{}\nexit_code\t{}\nelapsed_s\t{}\ncreated_unix\t{}\nlog_excerpt\t{}\n",
        entry.passed,
        entry.exit_code,
        entry.elapsed_s,
        entry.created_unix,
        escape(clip(&entry.log_excerpt)),
    )
}

fn decode(text: &str) -> Option<(GateCacheEntry, ManifestCapture)> {
    // The final newline proves the last field was not truncated.
    let mut lines = text.strip_suffix('\n')?.split('\n');
    let header = lines.next()?;
    if !matches!(header, HEADER | TEST_HEADER) {
        return None;
    }
    let mut field = |name: &str| lines.next()?.strip_prefix(name)?.strip_prefix('\t');
    let entry = GateCacheEntry {
        passed: field("passed")?.parse().ok()?,
        exit_code: field("exit_code")?.parse().ok()?,
        elapsed_s: field("elapsed_s")?.parse().ok()?,
        created_unix: field("created_unix")?.parse().ok()?,
        log_excerpt: unescape(field("log_excerpt")?)?,
    };
    let capture = if header == TEST_HEADER {
        let manifest = field("manifest")?;
        ManifestCapture::TestGate(decode_manifest(manifest, &mut lines)?)
    } else {
        ManifestCapture::VerdictOnly
    };
    (valid_elapsed(entry.elapsed_s) && lines.next().is_none()).then_some((entry, capture))
}

fn decode_manifest<'a>(
    header: &str,
    lines: &mut impl Iterator<Item = &'a str>,
) -> Option<Option<TestManifest>> {
    let (format, count) = header.split_once('\t')?;
    let count: usize = count.parse().ok()?;
    let format = match format {
        "none" => return (count == 0).then_some(None),
        "xcresult-json" => ManifestFormat::XcresultJson,
        "junit-xml" => ManifestFormat::JunitXml,
        "cargo-json" => ManifestFormat::CargoJson,
        "cargo-stdout" => ManifestFormat::CargoStdout,
        "swift-stdout" => ManifestFormat::SwiftStdout,
        "go-stdout" => ManifestFormat::GoStdout,
        "go-json" => ManifestFormat::GoJson,
        "python-stdout" => ManifestFormat::PythonStdout,
        "js-tap" => ManifestFormat::JsTap,
        "swarm-jsonl" => ManifestFormat::SwarmJsonl,
        _ => return None,
    };
    let mut manifest = TestManifest::new(format);
    for _ in 0..count {
        let mut fields = lines.next()?.split('\t');
        let id = TestId(unescape(fields.next()?)?);
        let outcome = match fields.next()? {
            "passed" => TestOutcome::Passed,
            "failed" => TestOutcome::Failed,
            "skipped" => TestOutcome::Skipped,
            "unknown" => TestOutcome::Unknown,
            _ => return None,
        };
        let duration = fields.next()?;
        let record = TestRecord {
            outcome,
            duration_ms: if duration.is_empty() {
                None
            } else {
                Some(duration.parse().ok()?)
            },
            base_id: unescape_optional(fields.next()?)?,
            file_hint: unescape_optional(fields.next()?)?,
        };
        if fields.next().is_some() || manifest.entries.insert(id, record).is_some() {
            return None;
        }
    }
    Some(Some(manifest))
}

fn escape_optional(value: Option<&str>) -> String {
    value.map_or_else(String::new, |value| format!("+{}", escape(value)))
}

fn unescape_optional(value: &str) -> Option<Option<String>> {
    if value.is_empty() {
        Some(None)
    } else {
        Some(Some(unescape(value.strip_prefix('+')?)?))
    }
}

fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape(value: &str) -> Option<String> {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match chars.next()? {
            '\\' => '\\',
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            _ => return None,
        });
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::thread;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "swarm-gate-cache-{label}-{}-{}",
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

    fn key(tree: &str, cmd: &str, cone: &str) -> GateCacheKey {
        GateCacheKey {
            tree_hash: tree.into(),
            test_cmd: cmd.into(),
            cone_fingerprint: cone.into(),
        }
    }

    fn now_unix() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    fn entry(elapsed_s: f64, log: &str) -> GateCacheEntry {
        GateCacheEntry {
            passed: true,
            exit_code: 0,
            elapsed_s,
            created_unix: now_unix(),
            log_excerpt: log.into(),
        }
    }

    #[test]
    fn p1_cache_v4_binds_inputs_and_rejects_v3() {
        let dir = TempDir::new("inputs");
        let cache = GateCache::open(&dir.0).unwrap();
        let ctx = crate::process::RunContext::isolated(true);
        let mut config = crate::config::SwarmConfig::default();
        let base = configured_fingerprint("rust", Some(&config));
        config.worker.env.insert("MODE".into(), "debug".into());
        let worker = configured_fingerprint("rust", Some(&config));
        assert_ne!(base, worker);
        config.cache.env.insert("MODE".into(), "debug".into());
        assert_ne!(worker, configured_fingerprint("rust", Some(&config)));

        let path = dir.0.join("seed.db");
        fs::write(&path, b"one").unwrap();
        let specs = [crate::sidecar::SidecarSpec {
            name: "db".into(),
            kind: crate::sidecar::SidecarKind::Sqlite,
            template: Some(path.clone()),
            init_sql: None,
        }];
        let make = |tc: &str, env, extra: &[(&str, String)]| {
            execution_fingerprint(tc, env, extra, &ctx, &specs)
                .map(|fp| key("tree", "test", "").to_v2("full", fp))
        };
        let original = make(&base, None, &[]).unwrap();
        cache
            .store_test(&original, &entry(2.0, "ok"), None)
            .unwrap();
        assert!(cache
            .lookup_test(&make(&base, None, &[]).unwrap(), false)
            .is_some());
        for changed in [
            make("new compiler", None, &[]),
            make(&base, Some(&config.cache.env), &[]),
            make(&base, None, &[("FILTER", "one".into())]),
        ] {
            assert!(cache.lookup_test(&changed.unwrap(), false).is_none());
        }
        fs::write(&path, b"two").unwrap();
        assert!(cache
            .lookup_test(&make(&base, None, &[]).unwrap(), false)
            .is_none());
        fs::write(&path, b"one").unwrap();
        ctx.set_gate_sandbox(Some(crate::sandbox::GateSandbox {
            config: crate::sandbox::SandboxConfig::default(),
            source_repo: dir.0.clone(),
            coordinator_dir: dir.0.clone(),
            objects_dir: None,
        }));
        assert_ne!(make(&base, None, &[]).unwrap(), original);
        fs::remove_file(&path).unwrap();
        assert!(make(&base, None, &[]).is_none());

        let file = cache.entry_path_digest(&original.digest());
        let text = fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("gate-cache\t4\n"));
        fs::write(file, text.replacen(TEST_HEADER, "gate-cache\t3", 1)).unwrap();
        assert!(cache.lookup_test(&original, true).is_none());
    }

    #[test]
    fn p1_cache_startup_prunes_old_passes_only() {
        let dir = TempDir::new("startup");
        let cache = GateCache::open(&dir.0).unwrap();
        let old = key("old", "test", "");
        let fresh = key("fresh", "test", "");
        let mut verdict = entry(1.0, "ok");
        cache.store(&fresh, &verdict).unwrap();
        verdict.created_unix = 1;
        cache.store(&old, &verdict).unwrap();
        cache.prune_on_startup();
        assert!(cache.lookup(&old).is_none());
        assert!(cache.lookup(&fresh).is_some());
    }

    #[test]
    fn digest_is_deterministic_and_sensitive_to_every_field() {
        let base = key("tree", "cargo test", "src/a.rs");
        assert_eq!(base.digest(), base.clone().digest());
        assert_eq!(base.digest().len(), 64);
        assert!(base.digest().bytes().all(|b| b.is_ascii_hexdigit()));
        for other in [
            key("tree2", "cargo test", "src/a.rs"),
            key("tree", "cargo test --all", "src/a.rs"),
            key("tree", "cargo test", "src/b.rs"),
            key("tree", "cargo test", ""),
        ] {
            assert_ne!(base.digest(), other.digest(), "{other:?}");
        }
        assert_ne!(key("ab", "c", "").digest(), key("a", "bc", "").digest());
        assert_ne!(key("a", "b\0", "c").digest(), key("a", "b", "\0c").digest());
    }

    #[test]
    fn counts_hits_and_misses_and_entries_survive_reopening() {
        let dir = TempDir::new("stats");
        let a = key("a", "test", "");
        let b = key("b", "test", "");
        let failed = GateCacheEntry {
            passed: false,
            exit_code: -9,
            ..entry(2.5, "line 1\n\tline\\2\r\nünïcode\n")
        };

        let cache = GateCache::open(dir.0.join("nested/cache")).unwrap();
        assert_eq!(cache.lookup(&a), None);
        cache.store(&a, &failed).unwrap();
        cache.store(&b, &entry(1.25, "")).unwrap();
        assert_eq!(cache.lookup(&a), Some(failed.clone()));
        assert_eq!(cache.lookup(&a), Some(failed.clone()));
        assert_eq!(cache.lookup(&b).unwrap().log_excerpt, "");
        assert_eq!(
            cache.stats(),
            GateCacheStats {
                hits: 3,
                misses: 1,
                saved_s: 6.25
            }
        );
        drop(cache);

        let reopened = GateCache::open(dir.0.join("nested/cache")).unwrap();
        assert_eq!(reopened.stats(), GateCacheStats::default());
        assert_eq!(reopened.lookup(&a), Some(failed));
        assert_eq!(reopened.stats().hits, 1);
        assert_eq!(reopened.stats().saved_s, 2.5);
    }

    #[test]
    fn long_logs_keep_their_tail_within_the_limit() {
        let dir = TempDir::new("clip");
        let cache = GateCache::open(&dir.0).unwrap();
        let k = key("t", "c", "");
        // Three-byte characters force the cut onto a character boundary.
        let log = format!("{}END", "€".repeat(3000));
        cache.store(&k, &entry(1.0, &log)).unwrap();
        let stored = cache.lookup(&k).unwrap().log_excerpt;
        assert!(stored.len() <= MAX_LOG_EXCERPT);
        assert!(stored.len() > MAX_LOG_EXCERPT - 3);
        assert!(log.ends_with(&stored));
    }

    #[test]
    fn p0_manifests_round_trip_all_formats_with_records() {
        let dir = TempDir::new("manifest-formats");
        let cache = GateCache::open(&dir.0).unwrap();
        let key = key("tree", "test", "").to_v2("full", "");
        let verdict = entry(1.0, "ok");
        for format in [
            ManifestFormat::XcresultJson,
            ManifestFormat::JunitXml,
            ManifestFormat::CargoJson,
            ManifestFormat::CargoStdout,
            ManifestFormat::SwiftStdout,
            ManifestFormat::GoStdout,
            ManifestFormat::GoJson,
            ManifestFormat::PythonStdout,
            ManifestFormat::JsTap,
            ManifestFormat::SwarmJsonl,
        ] {
            let mut manifest = TestManifest::new(format);
            manifest.insert(
                TestId::from("suite::case[α\tβ]"),
                TestRecord {
                    outcome: TestOutcome::Passed,
                    duration_ms: Some(42),
                    base_id: Some("suite::case".into()),
                    file_hint: Some("tests/α\nβ".into()),
                },
            );
            manifest.insert(
                TestId::from("suite::skip"),
                TestRecord::new(TestOutcome::Skipped),
            );
            cache.store_test(&key, &verdict, Some(&manifest)).unwrap();
            assert_eq!(
                cache.lookup_test(&key, false),
                Some((verdict.clone(), Some(manifest))),
                "{format}"
            );
        }
    }

    #[test]
    fn p0_manifests_reject_unknown_format_names() {
        let verdict = encode_verdict(TEST_HEADER, &entry(1.0, "ok"));
        for name in ["unknown", "GoJson", "js-tap-extra", ""] {
            let encoded = format!("{verdict}manifest\t{name}\t0\n");
            assert!(decode(&encoded).is_none(), "{name:?}");
        }
    }

    #[test]
    fn test_gate_cache_round_trips_manifest_and_treats_legacy_verdict_as_miss() {
        let dir = TempDir::new("manifest");
        let key = key("tree", "test", "").to_v2("full", "");
        let long_log = "€".repeat(MAX_LOG_EXCERPT);
        let mut verdict = entry(1.0, &long_log);
        let cache = GateCache::open(&dir.0).unwrap();
        cache.store_v2(&key, &verdict).unwrap();
        assert!(cache.lookup_test(&key, true).is_none());
        assert!(cache.lookup_v2(&key).is_some());

        let mut manifest = TestManifest::new(ManifestFormat::XcresultJson);
        manifest.insert(
            TestId::from("suite::test(\"a\tb\n\\\")"),
            TestRecord {
                outcome: TestOutcome::Skipped,
                duration_ms: Some(u64::MAX),
                base_id: Some("suite::test".to_owned()),
                file_hint: Some("tests/space and ñ\r.swift".to_owned()),
            },
        );
        manifest.insert(
            TestId::from("suite::unknown"),
            TestRecord::new(TestOutcome::Unknown),
        );
        cache.store_test(&key, &verdict, Some(&manifest)).unwrap();
        let cache = GateCache::open(&dir.0).unwrap();
        let (stored, captured) = cache.lookup_test(&key, false).unwrap();
        assert_eq!(captured, Some(manifest));
        assert!(verdict.log_excerpt.ends_with(&stored.log_excerpt));
        assert!(stored.log_excerpt.len() <= MAX_LOG_EXCERPT);

        let path = cache.entry_path_digest(&key.digest());
        let contents = fs::read_to_string(&path).unwrap();
        let (truncated, _) = contents.trim_end_matches('\n').rsplit_once('\n').unwrap();
        fs::write(&path, format!("{truncated}\n")).unwrap();
        assert!(cache.lookup_test(&key, true).is_none());

        verdict.passed = false;
        verdict.exit_code = 1;
        cache.store_test(&key, &verdict, None).unwrap();
        assert!(cache.lookup_test(&key, false).is_none());
        assert_eq!(cache.lookup_test(&key, true).unwrap().1, None);
    }

    #[test]
    fn malformed_entries_are_misses() {
        let dir = TempDir::new("malformed");
        let cache = GateCache::open(&dir.0).unwrap();
        let k = key("t", "c", "");
        let good = encode_verdict(HEADER, &entry(1.0, "log"));
        for bad in ["", "garbage\n", &good[..good.len() - 2]] {
            fs::write(cache.entry_path(&k), bad).unwrap();
            assert_eq!(cache.lookup(&k), None, "{bad:?}");
        }
        assert_eq!(cache.stats().misses, 3);
    }

    #[test]
    fn rejects_unusable_elapsed_times() {
        let dir = TempDir::new("elapsed");
        let cache = GateCache::open(&dir.0).unwrap();
        for bad in [f64::NAN, f64::INFINITY, -1.0] {
            let err = cache
                .store(&key("t", "c", ""), &entry(bad, ""))
                .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn concurrent_readers_and_writers_never_see_partial_entries() {
        let dir = TempDir::new("concurrent");
        let cache = GateCache::open(&dir.0).unwrap();
        let shared = key("shared", "test", "");
        let variants: Vec<_> = ["a", "b", "c", "d"]
            .iter()
            .map(|s| entry(1.0, &s.repeat(MAX_LOG_EXCERPT)))
            .collect();
        cache.store(&shared, &variants[0]).unwrap();

        thread::scope(|scope| {
            for (i, variant) in variants.iter().enumerate() {
                let (cache, shared, variants) = (&cache, &shared, &variants);
                scope.spawn(move || {
                    for n in 0..25 {
                        cache.store(shared, variant).unwrap();
                        let seen = cache.lookup(shared).expect("shared entry vanished");
                        assert!(variants.contains(&seen));
                        let own = key(&format!("{i}-{n}"), "test", "");
                        cache.store(&own, variant).unwrap();
                        assert_eq!(cache.lookup(&own).as_ref(), Some(variant));
                    }
                });
            }
        });

        let stats = cache.stats();
        assert_eq!((stats.hits, stats.misses), (200, 0));
        assert_eq!(stats.saved_s, 200.0);
        // One file per key and no leftover temp files.
        assert_eq!(fs::read_dir(&cache.entries).unwrap().count(), 101);
    }

    #[test]
    fn prune_removes_stale_entries_and_keeps_fresh_ones() {
        let dir = TempDir::new("prune");
        let cache = GateCache::open(&dir.0).unwrap();
        let stale = key("stale", "test", "");
        let fresh = key("fresh", "test", "");
        let future = key("future", "test", "");
        let at = |created_unix| GateCacheEntry {
            created_unix,
            ..entry(1.0, "")
        };
        cache.store(&stale, &at(now_unix() - 7200)).unwrap();
        cache.store(&fresh, &at(now_unix())).unwrap();
        cache.store(&future, &at(now_unix() + 7200)).unwrap();
        // A recent temp file may belong to a write still in progress.
        let in_flight = cache.entries.join(".in-flight.tmp");
        fs::write(&in_flight, "partial").unwrap();

        let hour = Duration::from_secs(3600);
        assert_eq!(cache.prune_older_than(hour).unwrap(), 1);
        assert_eq!(cache.lookup(&stale), None);
        assert!(cache.lookup(&fresh).is_some());
        assert!(cache.lookup(&future).is_some());
        assert!(in_flight.exists());
        assert_eq!(cache.prune_older_than(hour).unwrap(), 0);
    }

    #[test]
    fn failed_verdicts_older_than_an_hour_are_misses() {
        let dir = TempDir::new("failed-expiry");
        let cache = GateCache::open(&dir.0).unwrap();
        let failed = |created_unix| GateCacheEntry {
            passed: false,
            exit_code: 1,
            created_unix,
            ..entry(1.0, "")
        };
        let old = key("old", "test", "").to_v2("full", "");
        let new = key("new", "test", "").to_v2("full", "");
        let future = key("future", "test", "").to_v2("full", "");
        cache
            .store_test(&old, &failed(now_unix() - 7200), None)
            .unwrap();
        cache.store_test(&new, &failed(now_unix()), None).unwrap();
        cache
            .store_test(&future, &failed(now_unix() + 7200), None)
            .unwrap();

        assert!(cache.lookup_v2(&old).is_none());
        assert!(cache.lookup_test(&old, true).is_none());
        assert!(cache.lookup_v2(&new).is_some());
        assert!(cache.lookup_test(&new, true).is_some());
        assert!(cache.lookup_v2(&future).is_some());
        assert_eq!(cache.stats().misses, 2);
    }

    #[test]
    fn passed_verdicts_do_not_expire() {
        let dir = TempDir::new("passed-expiry");
        let cache = GateCache::open(&dir.0).unwrap();
        let k = key("passed", "test", "").to_v2("full", "");
        let old = GateCacheEntry {
            created_unix: now_unix() - 7200,
            ..entry(1.0, "")
        };
        cache.store_v2(&k, &old).unwrap();
        assert_eq!(cache.lookup_v2(&k), Some(old));
    }

    #[test]
    fn git_tree_hash_resolves_revisions() {
        let dir = TempDir::new("git");
        let git = |args: &[&str]| {
            let out = crate::process::git_command(&dir.0)
                .args(["-c", "user.name=t", "-c", "user.email=t@localhost"])
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
            String::from_utf8(out.stdout).unwrap().trim().to_string()
        };
        git(&["init", "--quiet"]);
        fs::write(dir.0.join("file"), "content").unwrap();
        git(&["add", "file"]);
        let tree = git(&["write-tree"]);
        git(&["commit", "--quiet", "-m", "one"]);

        assert_eq!(GateCache::git_tree_hash(&dir.0, "HEAD").unwrap(), tree);
        assert!(GateCache::git_tree_hash(&dir.0, "no-such-rev").is_err());
    }

    #[test]
    fn v2_keys_distinguish_tier_and_toolchain_and_ignore_v1_entries() {
        let dir = TempDir::new("v2");
        let cache = GateCache::open(&dir.0).unwrap();

        let fast_xcode16 = GateCacheKeyV2::new(
            "tree-abc",
            "scripts/verify fast",
            "fast",
            "Sources/A.swift",
            "xcode-16.2",
        );
        let full_xcode16 = GateCacheKeyV2::new(
            "tree-abc",
            "scripts/verify fast",
            "full",
            "Sources/A.swift",
            "xcode-16.2",
        );
        let fast_xcode17 = GateCacheKeyV2::new(
            "tree-abc",
            "scripts/verify fast",
            "fast",
            "Sources/A.swift",
            "xcode-17.0",
        );

        assert_ne!(fast_xcode16.digest(), full_xcode16.digest());
        assert_ne!(fast_xcode16.digest(), fast_xcode17.digest());

        let verdict = entry(12.5, "passed");
        cache.store_v2(&fast_xcode16, &verdict).unwrap();
        assert_eq!(cache.lookup_v2(&fast_xcode16), Some(verdict.clone()));
        assert_eq!(cache.lookup_v2(&full_xcode16), None);
        assert_eq!(cache.lookup_v2(&fast_xcode17), None);

        // Verify stored file uses gate-cache\t2 header.
        let stored_text =
            fs::read_to_string(cache.entry_path_digest(&fast_xcode16.digest())).unwrap();
        assert!(stored_text.starts_with("gate-cache\t2\n"), "{stored_text}");

        // Legacy v1 entry on disk is gracefully treated as a miss.
        let v1_key = GateCacheKeyV2::new("tree-old", "test", "full", "", "rustc-1.86");
        let v1_body = format!(
            "gate-cache\t1\npassed\ttrue\nexit_code\t0\nelapsed_s\t1.0\ncreated_unix\t{}\nlog_excerpt\tok\n",
            now_unix()
        );
        fs::write(cache.entry_path_digest(&v1_key.digest()), v1_body).unwrap();
        assert_eq!(cache.lookup_v2(&v1_key), None);
    }

    #[test]
    fn default_persistent_cache_dir_includes_repo_id_and_gate_verdicts() {
        let p = default_persistent_cache_dir("sample-app-a1b2c3d4");
        assert!(
            p.ends_with(Path::new("cache/sample-app-a1b2c3d4/gate-verdicts")),
            "{}",
            p.display()
        );
    }
}
