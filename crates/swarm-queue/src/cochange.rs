//! Language-agnostic Git co-change coupling graph (Pillar 6.3).
//!
//! Mines non-merge Git history in a single pass with zero external dependencies
//! to predict hidden file coupling across languages where static import parsing
//! is incomplete or unavailable (such as Swift's module-level imports):
//! - Filters bulk commits touching `> 25` files.
//! - Excludes hub noise files (`*.pbxproj`, `*.lock`, `Package.resolved`,
//!   `CHANGELOG.md`) from transitive pair propagation while exposing them via
//!   [`CoChangeGraph::hub_files`].
//! - Computes exponentially time-decayed (90-day half-life) directional
//!   confidence `P(B|A)` with Laplace smoothing (`alpha = 1.0`) and statistical
//!   lift (`>= 1.5`), retaining up to top-15 neighbors per file.
//! - Stores an incremental atomic cache in `<git-common-dir>/swarm/cochange-v1.tsv`
//!   so it is shared across worktrees and never dirties `git status`.

use crate::process::git_command;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Maximum number of commits mined on a full build.
pub const DEFAULT_MAX_COMMITS: usize = 3000;
/// Commits touching more than this many files are dropped as bulk formatting/renames.
pub const DEFAULT_MAX_FILES_PER_COMMIT: usize = 25;
/// Exponential decay half-life in days.
pub const DEFAULT_HALF_LIFE_DAYS: f64 = 90.0;
/// Laplace smoothing constant `alpha` in `P(B|A) = W(A,B) / (W(A) + alpha)`.
pub const DEFAULT_LAPLACE_ALPHA: f64 = 1.0;
/// Minimum raw co-change commit count required to emit an edge.
pub const DEFAULT_MIN_CO_COUNT: u32 = 3;
/// Minimum lift `W(A,B) * W_total / (W(A) * W(B))` required to emit an edge.
pub const DEFAULT_MIN_LIFT: f64 = 1.5;
/// Maximum retained neighbors per file.
pub const DEFAULT_MAX_NEIGHBORS_PER_FILE: usize = 15;

const CACHE_HEADER_PREFIX: &str = "cochange\t1\t";
const CACHE_FILENAME: &str = "cochange-v1.tsv";
const SECONDS_PER_DAY: f64 = 86_400.0;

/// Tunable parameters for mining and scoring a [`CoChangeGraph`].
#[derive(Clone, Debug, PartialEq)]
pub struct CoChangeConfig {
    pub max_commits: usize,
    pub max_files_per_commit: usize,
    pub half_life_days: f64,
    pub laplace_alpha: f64,
    pub min_co_count: u32,
    pub min_lift: f64,
    pub max_neighbors_per_file: usize,
}

impl Default for CoChangeConfig {
    fn default() -> Self {
        Self {
            max_commits: DEFAULT_MAX_COMMITS,
            max_files_per_commit: DEFAULT_MAX_FILES_PER_COMMIT,
            half_life_days: DEFAULT_HALF_LIFE_DAYS,
            laplace_alpha: DEFAULT_LAPLACE_ALPHA,
            min_co_count: DEFAULT_MIN_CO_COUNT,
            min_lift: DEFAULT_MIN_LIFT,
            max_neighbors_per_file: DEFAULT_MAX_NEIGHBORS_PER_FILE,
        }
    }
}

/// One directed co-change neighbor `A -> B` returned by [`CoChangeGraph::neighbors`].
#[derive(Clone, Debug, PartialEq)]
pub struct CoChangeNeighbor {
    pub path: String,
    /// Time-decayed Laplace-smoothed directional confidence `P(B | A)`.
    pub confidence: f64,
    /// Statistical lift `W(A, B) * W_total / (W(A) * W(B))`.
    pub lift: f64,
    /// Raw number of mined commits where both files changed together.
    pub co_count: u32,
}

#[derive(Clone, Debug)]
struct FileStat {
    path: String,
    count: u32,
    weight: f64,
}

#[derive(Clone, Debug)]
struct EdgeStat {
    co_count: u32,
    weight: f64,
}

#[derive(Clone, Debug)]
struct RawCommit {
    ts: i64,
    files: Vec<String>,
}

/// Time-decayed, lift-filtered Git co-change coupling graph with incremental
/// caching inside `<git-common-dir>/swarm/cochange-v1.tsv`.
#[derive(Clone, Debug)]
pub struct CoChangeGraph {
    head_sha: String,
    anchor_ts: i64,
    total_commits: u64,
    total_weight: f64,
    config: CoChangeConfig,
    files: Vec<FileStat>,
    file_ids: BTreeMap<String, usize>,
    edges: BTreeMap<(usize, usize), EdgeStat>,
    tracked: BTreeSet<String>,
    adjacency: BTreeMap<String, Vec<CoChangeNeighbor>>,
    hubs: BTreeSet<String>,
}

impl CoChangeGraph {
    /// Load the cached co-change graph from `<git-common-dir>/swarm/cochange-v1.tsv`,
    /// incrementally updating from `<cached_head>..HEAD` when possible or
    /// rebuilding on cache miss / history rewrite.
    pub fn load_or_build(repo: &Path) -> io::Result<Self> {
        Self::load_or_build_with_config(repo, CoChangeConfig::default())
    }

    /// Like [`CoChangeGraph::load_or_build`] with custom [`CoChangeConfig`].
    pub fn load_or_build_with_config(repo: &Path, config: CoChangeConfig) -> io::Result<Self> {
        let Some(head_sha) = resolve_head(repo)? else {
            return Ok(Self::empty(config));
        };
        let tracked = list_tracked_files(repo)?;
        let cache_file = Self::cache_path(repo)?;

        if let Some(mut cached) = read_cache(&cache_file, &config) {
            if cached.head_sha == head_sha {
                cached.tracked = tracked;
                cached.rebuild_index();
                return Ok(cached);
            }
            if is_ancestor(repo, &cached.head_sha, &head_sha)? {
                let range = format!("{}..{head_sha}", cached.head_sha);
                let delta = mine_commits(repo, Some(&range), config.max_commits)?;
                cached.fold_commits(&delta);
                cached.head_sha = head_sha;
                cached.tracked = tracked;
                cached.rebuild_index();
                let _ = write_cache_atomic(&cache_file, &cached);
                return Ok(cached);
            }
        }

        let commits = mine_commits(repo, None, config.max_commits)?;
        let mut graph = Self::empty(config);
        graph.head_sha = head_sha;
        graph.fold_commits(&commits);
        graph.tracked = tracked;
        graph.rebuild_index();
        let _ = write_cache_atomic(&cache_file, &graph);
        Ok(graph)
    }

    /// Resolve `<git-common-dir>/swarm/cochange-v1.tsv` for `repo`.
    pub fn cache_path(repo: &Path) -> io::Result<PathBuf> {
        let common = resolve_git_common_dir(repo)?;
        Ok(common.join("swarm").join(CACHE_FILENAME))
    }

    /// Return up to `top_k` tracked co-change neighbors of `file` whose
    /// directional confidence `P(neighbor | file) >= min_conf` (already filtered
    /// by `co_count >= min_co_count` and `lift >= min_lift`).
    pub fn neighbors(&self, file: &str, min_conf: f64, top_k: usize) -> Vec<CoChangeNeighbor> {
        if top_k == 0 {
            return Vec::new();
        }
        let norm = file.strip_prefix("./").unwrap_or(file);
        let Some(list) = self.adjacency.get(norm) else {
            return Vec::new();
        };
        list.iter()
            .filter(|n| n.confidence >= min_conf)
            .take(top_k)
            .cloned()
            .collect()
    }

    /// Tracked hub files in the repository: both known build-graph/lockfile
    /// noise hubs (`*.pbxproj`, `*.lock`, `Package.resolved`, `CHANGELOG.md`)
    /// and data-driven high-churn hubs (`> 5%` of mined commits and `> 10`
    /// coupled neighbors).
    pub fn hub_files(&self) -> Vec<String> {
        self.hubs.iter().cloned().collect()
    }

    /// The `HEAD` commit SHA represented by this graph.
    pub fn head_sha(&self) -> &str {
        &self.head_sha
    }

    /// Number of non-bulk commits folded into this graph.
    pub fn total_commits(&self) -> u64 {
        self.total_commits
    }

    fn empty(config: CoChangeConfig) -> Self {
        Self {
            head_sha: String::new(),
            anchor_ts: 0,
            total_commits: 0,
            total_weight: 0.0,
            config,
            files: Vec::new(),
            file_ids: BTreeMap::new(),
            edges: BTreeMap::new(),
            tracked: BTreeSet::new(),
            adjacency: BTreeMap::new(),
            hubs: BTreeSet::new(),
        }
    }

    fn decay_lambda(&self) -> f64 {
        let half_life_s = (self.config.half_life_days * SECONDS_PER_DAY).max(1.0);
        std::f64::consts::LN_2 / half_life_s
    }

    fn intern_file(&mut self, path: &str) -> usize {
        if let Some(&id) = self.file_ids.get(path) {
            return id;
        }
        let id = self.files.len();
        self.files.push(FileStat {
            path: path.to_owned(),
            count: 0,
            weight: 0.0,
        });
        self.file_ids.insert(path.to_owned(), id);
        id
    }

    fn fold_commits(&mut self, commits: &[RawCommit]) {
        let max_new_ts = commits.iter().map(|c| c.ts).max().unwrap_or(self.anchor_ts);
        let lambda = self.decay_lambda();

        if self.total_commits > 0 && max_new_ts > self.anchor_ts {
            let dt = (max_new_ts - self.anchor_ts) as f64;
            let factor = (-lambda * dt).exp();
            self.total_weight *= factor;
            for f in &mut self.files {
                f.weight *= factor;
            }
            for e in self.edges.values_mut() {
                e.weight *= factor;
            }
            self.anchor_ts = max_new_ts;
        } else if self.total_commits == 0 {
            self.anchor_ts = max_new_ts;
        }

        for commit in commits {
            if commit.files.is_empty() || commit.files.len() > self.config.max_files_per_commit {
                continue;
            }
            let age_s = (self.anchor_ts - commit.ts).max(0) as f64;
            let w_commit = (-lambda * age_s).exp();
            self.total_commits += 1;
            self.total_weight += w_commit;

            let mut pair_ids = Vec::with_capacity(commit.files.len());
            for path in &commit.files {
                let id = self.intern_file(path);
                self.files[id].count = self.files[id].count.saturating_add(1);
                self.files[id].weight += w_commit;
                if !is_excluded_hub_file(path) {
                    pair_ids.push(id);
                }
            }

            let m = pair_ids.len();
            if m >= 2 {
                let w_pair = w_commit / ((m - 1) as f64).sqrt();
                for i in 0..m {
                    for j in (i + 1)..m {
                        let (a, b) = if pair_ids[i] < pair_ids[j] {
                            (pair_ids[i], pair_ids[j])
                        } else {
                            (pair_ids[j], pair_ids[i])
                        };
                        let entry = self.edges.entry((a, b)).or_insert(EdgeStat {
                            co_count: 0,
                            weight: 0.0,
                        });
                        entry.co_count = entry.co_count.saturating_add(1);
                        entry.weight += w_pair;
                    }
                }
            }
        }
    }

    fn rebuild_index(&mut self) {
        self.adjacency.clear();
        self.hubs.clear();

        // Always expose tracked excluded hub files (`*.pbxproj`, `*.lock`,
        // `Package.resolved`, `CHANGELOG.md`).
        for path in &self.tracked {
            if is_excluded_hub_file(path) {
                self.hubs.insert(path.clone());
            }
        }

        if self.total_weight <= 0.0 {
            return;
        }

        let mut per_file: BTreeMap<usize, Vec<CoChangeNeighbor>> = BTreeMap::new();
        for (&(a, b), edge) in &self.edges {
            if edge.co_count < self.config.min_co_count {
                continue;
            }
            let fa = &self.files[a];
            let fb = &self.files[b];
            if !self.tracked.contains(&fa.path) || !self.tracked.contains(&fb.path) {
                continue;
            }
            if fa.weight <= 0.0 || fb.weight <= 0.0 {
                continue;
            }
            let lift = (edge.weight * self.total_weight) / (fa.weight * fb.weight);
            if lift < self.config.min_lift {
                continue;
            }
            let conf_ab = edge.weight / (fa.weight + self.config.laplace_alpha);
            let conf_ba = edge.weight / (fb.weight + self.config.laplace_alpha);

            per_file.entry(a).or_default().push(CoChangeNeighbor {
                path: fb.path.clone(),
                confidence: conf_ab,
                lift,
                co_count: edge.co_count,
            });
            per_file.entry(b).or_default().push(CoChangeNeighbor {
                path: fa.path.clone(),
                confidence: conf_ba,
                lift,
                co_count: edge.co_count,
            });
        }

        for (file_id, mut list) in per_file {
            list.sort_by(|x, y| {
                y.confidence
                    .total_cmp(&x.confidence)
                    .then_with(|| y.lift.total_cmp(&x.lift))
                    .then_with(|| x.path.cmp(&y.path))
            });
            let neighbor_count = list.len();
            list.truncate(self.config.max_neighbors_per_file);

            let fstat = &self.files[file_id];
            // Data-driven hub detection: touched in > 5% of commits and coupled to > 10 neighbors.
            if self.total_commits >= 20
                && (fstat.count as f64) > (self.total_commits as f64) * 0.05
                && neighbor_count > 10
            {
                self.hubs.insert(fstat.path.clone());
            }

            if !list.is_empty() {
                self.adjacency.insert(fstat.path.clone(), list);
            }
        }
    }
}

/// Return true if `path` is a known high-fanout hub noise file excluded from
/// transitive co-change pair propagation (`*.pbxproj`, `*.lock`,
/// `Package.resolved`, `CHANGELOG.md`).
pub fn is_excluded_hub_file(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    base.ends_with(".pbxproj")
        || base.ends_with(".lock")
        || base == "Package.resolved"
        || base.eq_ignore_ascii_case("CHANGELOG.md")
}

// ---------------------------------------------------------------------------
// Git commands & NUL/RS stream parsing
// ---------------------------------------------------------------------------

fn resolve_head(repo: &Path) -> io::Result<Option<String>> {
    let out = git_command(repo)
        .args(["rev-parse", "--verify", "HEAD"])
        .output()?;
    if !out.status.success() {
        return Ok(None);
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    Ok((!sha.is_empty()).then_some(sha))
}

fn resolve_git_common_dir(repo: &Path) -> io::Result<PathBuf> {
    let out = git_command(repo)
        .args(["rev-parse", "--git-common-dir"])
        .output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git rev-parse --git-common-dir failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    let p = PathBuf::from(raw);
    if p.is_absolute() {
        Ok(p)
    } else {
        Ok(repo.join(p))
    }
}

fn list_tracked_files(repo: &Path) -> io::Result<BTreeSet<String>> {
    let out = git_command(repo).args(["ls-files", "-z"]).output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git ls-files -z failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect())
}

fn is_ancestor(repo: &Path, ancestor: &str, head: &str) -> io::Result<bool> {
    let out = git_command(repo)
        .args(["merge-base", "--is-ancestor", ancestor, head])
        .output()?;
    Ok(out.status.success())
}

fn mine_commits(
    repo: &Path,
    range: Option<&str>,
    max_commits: usize,
) -> io::Result<Vec<RawCommit>> {
    let max_arg = format!("--max-count={max_commits}");
    let mut cmd = git_command(repo);
    cmd.args([
        "log",
        "--no-merges",
        "--format=%x1e%H%x20%ct%x00",
        "--name-only",
        "-z",
        &max_arg,
    ]);
    if let Some(r) = range {
        cmd.arg(r);
    }
    let out = cmd.output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "git log failed in {}: {}",
            repo.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(parse_git_log_z(&out.stdout))
}

fn parse_git_log_z(bytes: &[u8]) -> Vec<RawCommit> {
    let mut commits = Vec::new();
    for record in bytes.split(|&b| b == 0x1e) {
        if record.is_empty() {
            continue;
        }
        let Some(nul_pos) = record.iter().position(|&b| b == 0) else {
            continue;
        };
        let header = String::from_utf8_lossy(&record[..nul_pos]);
        let Some((_, ts_str)) = header.trim().split_once(' ') else {
            continue;
        };
        let Ok(ts) = ts_str.trim().parse::<i64>() else {
            continue;
        };

        let mut files = BTreeSet::new();
        let mut first_file = true;
        for chunk in record[nul_pos + 1..].split(|&b| b == 0) {
            if chunk.is_empty() {
                continue;
            }
            // Git emits a `\n` separator between the format header and the first
            // `--name-only -z` path.
            let cleaned = if first_file {
                first_file = false;
                chunk.strip_prefix(b"\n").unwrap_or(chunk)
            } else {
                chunk
            };
            if cleaned.is_empty() {
                continue;
            }
            files.insert(String::from_utf8_lossy(cleaned).into_owned());
        }

        if !files.is_empty() {
            commits.push(RawCommit {
                ts,
                files: files.into_iter().collect(),
            });
        }
    }
    commits
}

// ---------------------------------------------------------------------------
// Atomic TSV cache serialization (`<git-common-dir>/swarm/cochange-v1.tsv`)
// ---------------------------------------------------------------------------

fn encode_cache(graph: &CoChangeGraph) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "{CACHE_HEADER_PREFIX}{}\t{}\t{}\t{}\t{}\t{}\n",
        graph.head_sha,
        graph.anchor_ts,
        graph.total_commits,
        graph.total_weight,
        graph.config.max_files_per_commit,
        graph.config.half_life_days,
    ));
    for (id, f) in graph.files.iter().enumerate() {
        out.push_str(&format!(
            "F\t{id}\t{}\t{}\t{}\n",
            f.count,
            f.weight,
            escape_tsv(&f.path),
        ));
    }
    for (&(a, b), e) in &graph.edges {
        out.push_str(&format!("E\t{a}\t{b}\t{}\t{}\n", e.co_count, e.weight));
    }
    out
}

fn read_cache(path: &Path, config: &CoChangeConfig) -> Option<CoChangeGraph> {
    let text = fs::read_to_string(path).ok()?;
    // Require trailing newline so truncated writes are rejected.
    let body = text.strip_suffix('\n')?;
    let mut lines = body.split('\n');
    let header = lines.next()?.strip_prefix(CACHE_HEADER_PREFIX)?;
    let parts: Vec<&str> = header.split('\t').collect();
    if parts.len() != 6 {
        return None;
    }
    let head_sha = parts[0].to_owned();
    let anchor_ts: i64 = parts[1].parse().ok()?;
    let total_commits: u64 = parts[2].parse().ok()?;
    let total_weight: f64 = parts[3].parse().ok()?;
    let cached_max_files: usize = parts[4].parse().ok()?;
    let cached_half_life: f64 = parts[5].parse().ok()?;

    if cached_max_files != config.max_files_per_commit
        || (cached_half_life - config.half_life_days).abs() > 1e-6
        || !total_weight.is_finite()
        || total_weight < 0.0
    {
        return None;
    }

    let mut graph = CoChangeGraph::empty(config.clone());
    graph.head_sha = head_sha;
    graph.anchor_ts = anchor_ts;
    graph.total_commits = total_commits;
    graph.total_weight = total_weight;

    for line in lines {
        if let Some(rest) = line.strip_prefix("F\t") {
            let cols: Vec<&str> = rest.split('\t').collect();
            if cols.len() != 4 {
                return None;
            }
            let id: usize = cols[0].parse().ok()?;
            let count: u32 = cols[1].parse().ok()?;
            let weight: f64 = cols[2].parse().ok()?;
            let path = unescape_tsv(cols[3])?;
            if id != graph.files.len() || !weight.is_finite() || weight < 0.0 {
                return None;
            }
            graph.file_ids.insert(path.clone(), id);
            graph.files.push(FileStat {
                path,
                count,
                weight,
            });
        } else {
            let rest = line.strip_prefix("E\t")?;
            let cols: Vec<&str> = rest.split('\t').collect();
            if cols.len() != 4 {
                return None;
            }
            let a: usize = cols[0].parse().ok()?;
            let b: usize = cols[1].parse().ok()?;
            let co_count: u32 = cols[2].parse().ok()?;
            let weight: f64 = cols[3].parse().ok()?;
            if a >= graph.files.len()
                || b >= graph.files.len()
                || a >= b
                || !weight.is_finite()
                || weight < 0.0
            {
                return None;
            }
            graph.edges.insert((a, b), EdgeStat { co_count, weight });
        }
    }

    Some(graph)
}

fn write_cache_atomic(path: &Path, graph: &CoChangeGraph) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("cochange cache path has no parent"))?;
    fs::create_dir_all(parent)?;

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp = parent.join(format!(
        ".cochange-{}-{}-{nanos}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed),
    ));

    let payload = encode_cache(graph);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let write_res = file
        .write_all(payload.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);

    let publish_res = write_res.and_then(|()| fs::rename(&temp, path));
    if publish_res.is_err() {
        let _ = fs::remove_file(&temp);
    }
    publish_res
}

fn escape_tsv(value: &str) -> String {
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

fn unescape_tsv(value: &str) -> Option<String> {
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

    struct TestRepo(PathBuf);

    impl TestRepo {
        fn new(label: &str) -> Self {
            static NONCE: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!(
                "swarm-cochange-{label}-{}-{}",
                std::process::id(),
                NONCE.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(&root).unwrap();
            let repo = Self(root);
            repo.git(&["init", "--quiet"], 1_700_000_000);
            repo
        }

        fn git(&self, args: &[&str], unix_ts: i64) -> String {
            let ts = format!("{unix_ts} +0000");
            let out = git_command(&self.0)
                .args([
                    "-c",
                    "user.name=Test",
                    "-c",
                    "user.email=test@localhost",
                    "-c",
                    "commit.gpgsign=false",
                ])
                .env("GIT_AUTHOR_DATE", &ts)
                .env("GIT_COMMITTER_DATE", &ts)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        }

        fn commit_files(&self, files: &[(&str, &str)], msg: &str, unix_ts: i64) {
            for (rel, body) in files {
                let full = self.0.join(rel);
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent).unwrap();
                }
                fs::write(full, body).unwrap();
                self.git(&["add", rel], unix_ts);
            }
            self.git(&["commit", "--quiet", "-m", msg], unix_ts);
        }
    }

    impl Drop for TestRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn mines_cochange_excludes_pbxproj_hubs_and_filters_bulk_commits() {
        let repo = TestRepo::new("mining");
        let base_ts = 1_750_000_000i64;

        // 4 coupled commits touching SalaryCap.swift + SalaryCapTests.swift + project.pbxproj.
        for i in 0..4 {
            repo.commit_files(
                &[
                    ("Sources/SalaryCap.swift", &format!("let cap = {i}")),
                    ("Tests/SalaryCapTests.swift", &format!("// cap test {i}")),
                    (
                        "App.xcodeproj/project.pbxproj",
                        &format!("// pbxproj rev {i}"),
                    ),
                ],
                &format!("cap change {i}"),
                base_ts + i * 3600,
            );
        }

        // 4 separate commits touching Unrelated.swift + project.pbxproj:
        // project.pbxproj must NOT transitively couple Unrelated.swift to SalaryCap.swift.
        for i in 0..4 {
            repo.commit_files(
                &[
                    ("Sources/Unrelated.swift", &format!("let u = {i}")),
                    (
                        "App.xcodeproj/project.pbxproj",
                        &format!("// pbxproj unrelated {i}"),
                    ),
                ],
                &format!("unrelated {i}"),
                base_ts + (10 + i) * 3600,
            );
        }

        // 6 background single-file commits for realistic commit population (so lift >= 1.5).
        for i in 0..6 {
            repo.commit_files(
                &[(&format!("Sources/Bg{i}.swift"), "let bg = true")],
                &format!("bg {i}"),
                base_ts + (20 + i) * 3600,
            );
        }

        // 4 bulk formatting commits touching 30 files (>25) -> MUST be ignored!
        for rev in 0..4 {
            let bulk: Vec<(String, String)> = (0..30)
                .map(|k| (format!("Sources/Bulk{k}.swift"), format!("// fmt {rev}")))
                .collect();
            let refs: Vec<(&str, &str)> =
                bulk.iter().map(|(p, c)| (p.as_str(), c.as_str())).collect();
            repo.commit_files(
                &refs,
                &format!("bulk fmt {rev}"),
                base_ts + (40 + rev) * 3600,
            );
        }

        let graph = CoChangeGraph::load_or_build(&repo.0).unwrap();
        // 4 + 4 + 6 = 14 non-bulk commits (all 4 bulk commits excluded).
        assert_eq!(graph.total_commits(), 14);

        // Cache lives inside <git-common-dir>/swarm/cochange-v1.tsv and never dirties git status.
        let cache = CoChangeGraph::cache_path(&repo.0).unwrap();
        assert!(cache.is_file(), "expected cache at {}", cache.display());
        assert_eq!(
            repo.git(&["status", "--porcelain"], base_ts),
            "",
            "cochange cache must never dirty git status"
        );

        // SalaryCap.swift <-> SalaryCapTests.swift strongly coupled.
        let cap_neighbors = graph.neighbors("Sources/SalaryCap.swift", 0.25, 10);
        assert_eq!(cap_neighbors.len(), 1);
        assert_eq!(cap_neighbors[0].path, "Tests/SalaryCapTests.swift");
        assert!(cap_neighbors[0].confidence >= 0.7);
        assert!(cap_neighbors[0].lift >= 1.5);
        assert_eq!(cap_neighbors[0].co_count, 4);

        // project.pbxproj is exposed as a hub file, NOT a transitive neighbor.
        assert!(graph
            .hub_files()
            .contains(&"App.xcodeproj/project.pbxproj".to_owned()));
        assert!(graph
            .neighbors("App.xcodeproj/project.pbxproj", 0.0, 10)
            .is_empty());
        assert!(graph
            .neighbors("Sources/Unrelated.swift", 0.0, 10)
            .is_empty());

        // Bulk-formatted files have zero co-change neighbors.
        assert!(graph.neighbors("Sources/Bulk0.swift", 0.0, 10).is_empty());
    }

    #[test]
    fn incremental_cache_update_and_time_decay_match_full_rebuild() {
        let repo = TestRepo::new("incremental");
        let t0 = 1_700_000_000i64;

        // Initial history: A <-> B coupled 3 times, plus 6 background commits.
        for i in 0..3 {
            repo.commit_files(
                &[
                    ("src/a.rs", &format!("// a {i}")),
                    ("src/b.rs", &format!("// b {i}")),
                ],
                &format!("ab {i}"),
                t0 + i * 60,
            );
        }
        for i in 0..6 {
            repo.commit_files(
                &[(&format!("src/bg{i}.rs"), "// bg")],
                &format!("bg {i}"),
                t0 + (10 + i) * 60,
            );
        }

        let first = CoChangeGraph::load_or_build(&repo.0).unwrap();
        assert_eq!(first.total_commits(), 9);
        assert_eq!(first.neighbors("src/a.rs", 0.25, 5).len(), 1);

        // Fast-path cache hit when HEAD hasn't moved.
        let cached_hit = CoChangeGraph::load_or_build(&repo.0).unwrap();
        assert_eq!(cached_hit.head_sha(), first.head_sha());
        assert_eq!(
            cached_hit.neighbors("src/a.rs", 0.25, 5),
            first.neighbors("src/a.rs", 0.25, 5)
        );

        // Advance time by 90 days (1 half-life) and add 3 new commits coupling C <-> D.
        let t1 = t0 + 90 * 86_400;
        for i in 0..3 {
            repo.commit_files(
                &[
                    ("src/c.rs", &format!("// c {i}")),
                    ("src/d.rs", &format!("// d {i}")),
                ],
                &format!("cd {i}"),
                t1 + i * 60,
            );
        }

        // Incremental update via <cached_head>..HEAD.
        let incremental = CoChangeGraph::load_or_build(&repo.0).unwrap();
        assert_eq!(incremental.total_commits(), 12);

        // Compare incremental result against a fresh full rebuild (after deleting cache).
        let cache_path = CoChangeGraph::cache_path(&repo.0).unwrap();
        fs::remove_file(&cache_path).unwrap();
        let rebuilt = CoChangeGraph::load_or_build(&repo.0).unwrap();

        let inc_ab = &incremental.neighbors("src/a.rs", 0.0, 5)[0];
        let reb_ab = &rebuilt.neighbors("src/a.rs", 0.0, 5)[0];
        assert!((inc_ab.confidence - reb_ab.confidence).abs() < 1e-6);
        assert!((inc_ab.lift - reb_ab.lift).abs() < 1e-6);

        let inc_cd = &incremental.neighbors("src/c.rs", 0.0, 5)[0];
        let reb_cd = &rebuilt.neighbors("src/c.rs", 0.0, 5)[0];
        assert!((inc_cd.confidence - reb_cd.confidence).abs() < 1e-6);
        // Recent pair (C,D) has higher decayed confidence than 90-day-old pair (A,B).
        assert!(inc_cd.confidence > inc_ab.confidence);
    }

    #[test]
    fn prunes_deleted_files_from_neighbors() {
        let repo = TestRepo::new("deleted");
        let t0 = 1_750_000_000i64;
        for i in 0..3 {
            repo.commit_files(
                &[
                    ("src/keep.rs", &format!("// keep {i}")),
                    ("src/gone.rs", &format!("// gone {i}")),
                ],
                &format!("pair {i}"),
                t0 + i * 60,
            );
        }
        for i in 0..6 {
            repo.commit_files(
                &[(&format!("src/other{i}.rs"), "// other")],
                &format!("other {i}"),
                t0 + (10 + i) * 60,
            );
        }
        repo.git(&["rm", "--quiet", "src/gone.rs"], t0 + 2000);
        repo.git(&["commit", "--quiet", "-m", "remove gone"], t0 + 2000);

        let graph = CoChangeGraph::load_or_build(&repo.0).unwrap();
        assert!(graph.neighbors("src/keep.rs", 0.0, 10).is_empty());
    }

    #[test]
    fn handles_empty_repo_corrupt_cache_asymmetry_and_other_hub_files() {
        let repo = TestRepo::new("edge-cases");
        let empty = CoChangeGraph::load_or_build(&repo.0).unwrap();
        assert_eq!(empty.total_commits(), 0);
        assert!(empty.hub_files().is_empty());

        let t0 = 1_750_000_000i64;
        // Asymmetric coupling: rare.swift changes 3 times (always with core.swift);
        // core.swift also changes 3 extra times alone -> P(core|rare) > P(rare|core).
        for i in 0..3 {
            repo.commit_files(
                &[
                    ("Sources/Rare.swift", &format!("let r = {i}")),
                    ("Sources/Core.swift", &format!("let c = {i}")),
                    ("Package.resolved", &format!("rev {i}")),
                    ("Cargo.lock", &format!("lock {i}")),
                    ("CHANGELOG.md", &format!("entry {i}")),
                ],
                &format!("pair {i}"),
                t0 + i * 60,
            );
        }
        for i in 0..3 {
            repo.commit_files(
                &[("Sources/Core.swift", &format!("let solo = {i}"))],
                &format!("core solo {i}"),
                t0 + (10 + i) * 60,
            );
        }
        for i in 0..10 {
            repo.commit_files(
                &[(&format!("Sources/Other{i}.swift"), "let x = 1")],
                &format!("other {i}"),
                t0 + (20 + i) * 60,
            );
        }

        let g = CoChangeGraph::load_or_build(&repo.0).unwrap();
        let rare_to_core = &g.neighbors("Sources/Rare.swift", 0.0, 5)[0];
        let core_to_rare = &g.neighbors("Sources/Core.swift", 0.0, 5)[0];
        assert_eq!(rare_to_core.path, "Sources/Core.swift");
        assert_eq!(core_to_rare.path, "Sources/Rare.swift");
        assert!(rare_to_core.confidence > core_to_rare.confidence);

        let hubs = g.hub_files();
        assert!(hubs.contains(&"Package.resolved".to_owned()));
        assert!(hubs.contains(&"Cargo.lock".to_owned()));
        assert!(hubs.contains(&"CHANGELOG.md".to_owned()));

        // Corrupt cache triggers clean rebuild without error.
        let cache = CoChangeGraph::cache_path(&repo.0).unwrap();
        fs::write(&cache, "corrupted garbage without newline").unwrap();
        let rebuilt = CoChangeGraph::load_or_build(&repo.0).unwrap();
        assert_eq!(rebuilt.total_commits(), g.total_commits());
        assert_eq!(
            rebuilt.neighbors("Sources/Rare.swift", 0.0, 5),
            g.neighbors("Sources/Rare.swift", 0.0, 5)
        );
    }

    #[test]
    fn shares_cache_across_git_worktrees_via_git_common_dir() {
        let repo = TestRepo::new("worktree");
        let t0 = 1_750_000_000i64;
        for i in 0..3 {
            repo.commit_files(
                &[
                    ("src/x.rs", &format!("// x {i}")),
                    ("src/y.rs", &format!("// y {i}")),
                ],
                &format!("xy {i}"),
                t0 + i * 60,
            );
        }
        for i in 0..6 {
            repo.commit_files(
                &[(&format!("src/z{i}.rs"), "// z")],
                &format!("z {i}"),
                t0 + (10 + i) * 60,
            );
        }

        let wt_path = repo.0.parent().unwrap().join(format!(
            "swarm-cochange-wt-{}",
            repo.0.file_name().unwrap().to_string_lossy()
        ));
        let _ = fs::remove_dir_all(&wt_path);
        repo.git(
            &["worktree", "add", "--detach", wt_path.to_str().unwrap()],
            t0 + 1000,
        );

        let main_cache = CoChangeGraph::cache_path(&repo.0).unwrap();
        let wt_cache = CoChangeGraph::cache_path(&wt_path).unwrap();
        assert_eq!(
            fs::canonicalize(main_cache.parent().unwrap().parent().unwrap()).unwrap(),
            fs::canonicalize(wt_cache.parent().unwrap().parent().unwrap()).unwrap()
        );

        let g_wt = CoChangeGraph::load_or_build(&wt_path).unwrap();
        assert_eq!(g_wt.neighbors("src/x.rs", 0.25, 5).len(), 1);
        assert!(main_cache.is_file());

        let _ = fs::remove_dir_all(&wt_path);
    }
}
