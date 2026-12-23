//! Persistent finding history ledger stored outside target repositories.
//!
//! Never excludes previously investigated areas: the 24-cycle repository
//! discovery campaign produced more selected repairs in its third rotation
//! (23) than its first (22). Instead, the ledger scores candidate files using
//! recent changes, historical defect density, coverage, unexplored behavior,
//! prior rejections, dependency changes, and staleness.
//!
//! Separates investigations, confirmed reproductions, repair attempts,
//! verified repairs, and rejections, and preserves unknown costs as `None`.

use std::collections::BTreeMap;
use std::io::{self, Error};
use std::path::{Path, PathBuf};

use crate::config::expand_swarm_path;
use crate::json::{field, obj, parse_json, string, strings, JsonVal as J};
use crate::process::read_git;
use crate::run_record::write_atomic;
use crate::sha256::sha256_hex;
use crate::util::now_unix;
use swarm_workspace::nofollow;

const LEDGER_VERSION: u64 = 2;
const MAX_LEDGER_BYTES: usize = 2 * 1024 * 1024;
const MAX_RECENT_STATUSES: usize = 10;

const DEPENDENCY_FILES: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "pyproject.toml",
    "requirements.txt",
    "setup.py",
    "setup.cfg",
    "uv.lock",
    "package.json",
    "package-lock.json",
];

/// Distinct ledger event types so audit confirmations and repair attempts
/// are never conflated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LedgerEvent<'a> {
    Audit { status: &'a str },
    RepairAttempt { verified: bool },
}

/// Historical record for a single repository-relative file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileHistory {
    pub last_investigated_at: u64,
    pub last_commit: String,
    pub investigations: usize,
    pub confirmed_reproductions: usize,
    pub rejected_findings: usize,
    pub repair_attempts: usize,
    pub verified_repairs: usize,
    /// `None` until at least one known monetary cost has been observed.
    pub estimated_cost_usd: Option<f64>,
    pub recent_statuses: Vec<String>,
}

impl FileHistory {
    fn to_json(&self) -> J {
        obj([
            (
                "last_investigated_at",
                J::Num(self.last_investigated_at as f64),
            ),
            ("last_commit", string(&self.last_commit)),
            ("investigations", J::Num(self.investigations as f64)),
            (
                "confirmed_reproductions",
                J::Num(self.confirmed_reproductions as f64),
            ),
            ("rejected_findings", J::Num(self.rejected_findings as f64)),
            ("repair_attempts", J::Num(self.repair_attempts as f64)),
            ("verified_repairs", J::Num(self.verified_repairs as f64)),
            (
                "estimated_cost_usd",
                self.estimated_cost_usd.map_or(J::Null, J::Num),
            ),
            ("recent_statuses", strings(&self.recent_statuses)),
        ])
    }

    fn from_json(val: &J) -> Self {
        let num = |k: &str| val.get(k).and_then(J::as_f64).unwrap_or(0.0);
        let recent_statuses = val
            .get("recent_statuses")
            .and_then(J::as_arr)
            .map(|items| {
                items
                    .iter()
                    .filter_map(J::as_str)
                    .map(str::to_owned)
                    .take(MAX_RECENT_STATUSES)
                    .collect()
            })
            .unwrap_or_default();
        // Read v1 field names as fallbacks when migrating existing ledgers.
        let confirmed = val
            .get("confirmed_reproductions")
            .or_else(|| val.get("reproduced_findings"))
            .and_then(J::as_f64)
            .unwrap_or(0.0);
        let verified = val
            .get("verified_repairs")
            .or_else(|| val.get("repaired_findings"))
            .and_then(J::as_f64)
            .unwrap_or(0.0);
        let repair_attempts = val
            .get("repair_attempts")
            .and_then(J::as_f64)
            .unwrap_or(verified);
        let estimated_cost_usd = match val.get("estimated_cost_usd") {
            Some(J::Num(n)) if n.is_finite() && *n >= 0.0 => Some(*n),
            _ => None,
        };
        Self {
            last_investigated_at: num("last_investigated_at").max(0.0) as u64,
            last_commit: field(val, "last_commit").to_owned(),
            investigations: num("investigations").max(0.0) as usize,
            confirmed_reproductions: confirmed.max(0.0) as usize,
            rejected_findings: num("rejected_findings").max(0.0) as usize,
            repair_attempts: repair_attempts.max(0.0) as usize,
            verified_repairs: verified.max(0.0) as usize,
            estimated_cost_usd,
            recent_statuses,
        }
    }
}

/// Per-repository finding history ledger.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FindingLedger {
    pub repo: String,
    pub files: BTreeMap<String, FileHistory>,
}

/// A candidate file annotated with its computed priority score and reasons.
#[derive(Clone, Debug, PartialEq)]
pub struct RankedArea {
    pub path: String,
    pub score: f64,
    pub reasons: Vec<String>,
}

impl RankedArea {
    pub fn to_json(&self) -> J {
        obj([
            ("path", string(&self.path)),
            ("score", J::Num(self.score)),
            ("reasons", strings(&self.reasons)),
        ])
    }
}

fn default_ledger_root() -> PathBuf {
    expand_swarm_path("~/.swarm/ledgers")
}

/// Resolve the external ledger file path for `repo` under `ledger_root`.
pub fn ledger_path_in(ledger_root: &Path, repo: &Path) -> io::Result<PathBuf> {
    let canonical = repo
        .canonicalize()
        .map_err(|e| Error::other(format!("{}: {e}", repo.display())))?;
    let digest = sha256_hex(canonical.to_string_lossy().as_bytes());
    Ok(ledger_root.join(format!("{}.json", &digest[..16])))
}

/// Resolve the external ledger file path for `repo` under `$SWARM_HOME/ledgers/`.
pub fn ledger_path(repo: &Path) -> io::Result<PathBuf> {
    ledger_path_in(&default_ledger_root(), repo)
}

/// Load the existing ledger for `repo` from `ledger_root`, or return an empty ledger.
pub fn load_in(ledger_root: &Path, repo: &Path) -> io::Result<FindingLedger> {
    let canonical = repo
        .canonicalize()
        .map_err(|e| Error::other(format!("{}: {e}", repo.display())))?;
    let path = ledger_path_in(ledger_root, &canonical)?;
    if !path.exists() {
        return Ok(FindingLedger {
            repo: canonical.to_string_lossy().into_owned(),
            files: BTreeMap::new(),
        });
    }
    let bytes = nofollow::read_file_no_follow(&path)?;
    if bytes.len() > MAX_LEDGER_BYTES {
        return Err(Error::other(format!(
            "oversized finding ledger {}",
            path.display()
        )));
    }
    let text = std::str::from_utf8(&bytes).map_err(Error::other)?;
    let val = parse_json(text).map_err(|e| Error::other(format!("{}: {e}", path.display())))?;
    let mut files = BTreeMap::new();
    if let Some(map) = val.get("files").and_then(J::as_obj) {
        for (k, v) in map {
            files.insert(k.clone(), FileHistory::from_json(v));
        }
    }
    Ok(FindingLedger {
        repo: canonical.to_string_lossy().into_owned(),
        files,
    })
}

/// Load the existing ledger for `repo` from `$SWARM_HOME/ledgers/`.
pub fn load(repo: &Path) -> io::Result<FindingLedger> {
    load_in(&default_ledger_root(), repo)
}

/// Atomically persist `ledger` under `ledger_root`. Returns `Ok(None)` if
/// `ledger_root` would land inside `repo`.
pub fn save_in(
    ledger_root: &Path,
    repo: &Path,
    ledger: &FindingLedger,
) -> io::Result<Option<PathBuf>> {
    let canonical = repo
        .canonicalize()
        .map_err(|e| Error::other(format!("{}: {e}", repo.display())))?;
    std::fs::create_dir_all(ledger_root)?;
    let root_canon = ledger_root.canonicalize()?;
    if root_canon.starts_with(&canonical) {
        return Ok(None);
    }
    let path = ledger_path_in(&root_canon, &canonical)?;
    let mut file_map = BTreeMap::new();
    for (k, v) in &ledger.files {
        file_map.insert(k.clone(), v.to_json());
    }
    let record = obj([
        ("version", J::Num(LEDGER_VERSION as f64)),
        ("repo", string(&ledger.repo)),
        ("files", J::Obj(file_map)),
    ]);
    write_atomic(&path, record.to_json_string().as_bytes())?;
    Ok(Some(path))
}

/// Atomically persist `ledger` outside `repo`.
pub fn save(repo: &Path, ledger: &FindingLedger) -> io::Result<Option<PathBuf>> {
    save_in(&default_ledger_root(), repo, ledger)
}

/// Record an audit or repair event into `ledger_root` without conflating
/// investigations, confirmations, repair attempts, verified repairs, or
/// unknown costs.
pub fn record_event_in(
    ledger_root: &Path,
    repo: &Path,
    paths: &[String],
    base_commit: &str,
    event: LedgerEvent<'_>,
    cost_usd: Option<f64>,
) -> io::Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut ledger = load_in(ledger_root, repo)?;
    let now = now_unix();
    let per_file_cost = cost_usd
        .filter(|c| c.is_finite() && *c >= 0.0)
        .map(|c| c / paths.len() as f64);

    for path in paths {
        let entry = ledger.files.entry(path.clone()).or_default();
        entry.last_investigated_at = now;
        if !base_commit.is_empty() {
            entry.last_commit = base_commit.to_owned();
        }
        let status_label = match event {
            LedgerEvent::Audit { status } => {
                entry.investigations += 1;
                match status {
                    "reproduced" => entry.confirmed_reproductions += 1,
                    "rejected" | "control_failed" => entry.rejected_findings += 1,
                    _ => {}
                }
                status
            }
            LedgerEvent::RepairAttempt { verified } => {
                entry.repair_attempts += 1;
                if verified {
                    entry.verified_repairs += 1;
                    "repaired"
                } else {
                    "repair_incomplete"
                }
            }
        };
        if let Some(delta) = per_file_cost {
            entry.estimated_cost_usd = Some(entry.estimated_cost_usd.unwrap_or(0.0) + delta);
        }
        entry.recent_statuses.insert(0, status_label.to_owned());
        entry.recent_statuses.truncate(MAX_RECENT_STATUSES);
    }
    let _ = save_in(ledger_root, repo, &ledger)?;
    Ok(())
}

/// Record an audit or repair event into `$SWARM_HOME/ledgers/`.
pub fn record_event(
    repo: &Path,
    paths: &[String],
    base_commit: &str,
    event: LedgerEvent<'_>,
    cost_usd: Option<f64>,
) -> io::Result<()> {
    record_event_in(
        &default_ledger_root(),
        repo,
        paths,
        base_commit,
        event,
        cost_usd,
    )
}

/// Score a candidate file using the seven prioritization signals without ever
/// dropping previously investigated files.
pub fn score_candidate(
    now: u64,
    recent_commits: usize,
    dep_changed: bool,
    history: Option<&FileHistory>,
) -> (f64, Vec<String>) {
    let mut score = 1.0_f64;
    let mut reasons = Vec::new();

    if recent_commits > 0 {
        let boost = (recent_commits.min(10) as f64) * 0.35;
        score += boost;
        reasons.push(format!("recent_changes={recent_commits} (+{boost:.2})"));
    }

    if dep_changed {
        score += 1.25;
        reasons.push("dependency_changed (+1.25)".to_owned());
    }

    match history {
        None
        | Some(FileHistory {
            investigations: 0,
            repair_attempts: 0,
            ..
        }) => {
            score += 1.5;
            reasons.push("unexplored (+1.50)".to_owned());
        }
        Some(h) => {
            // Historical defect density (rewards productive areas rather than skipping them).
            let denom = h.investigations.max(1) as f64;
            let density = h.confirmed_reproductions as f64 / denom;
            if density > 0.0 {
                let boost = density * 2.0;
                score += boost;
                reasons.push(format!(
                    "defect_density={}/{} (+{boost:.2})",
                    h.confirmed_reproductions,
                    h.investigations.max(1)
                ));
            }
            // Lower coverage still gets a gentle boost.
            let coverage_boost = 1.0 / (1.0 + h.investigations as f64 * 0.5);
            score += coverage_boost;
            reasons.push(format!(
                "coverage={} (+{coverage_boost:.2})",
                h.investigations
            ));
            // Prior rejected findings incur only a modest penalty so files stay eligible.
            if h.rejected_findings > 0 {
                let penalty = (h.rejected_findings.min(5) as f64) * 0.15;
                score -= penalty;
                reasons.push(format!(
                    "prior_rejections={} (-{penalty:.2})",
                    h.rejected_findings
                ));
            }
            // Time since last investigation (staleness boost, capped at 30 days).
            let days = now.saturating_sub(h.last_investigated_at) as f64 / 86_400.0;
            if days >= 1.0 {
                let boost = (days.min(30.0) / 30.0) * 1.0;
                score += boost;
                reasons.push(format!("age_days={days:.1} (+{boost:.2})"));
            }
        }
    }

    // Floor at 0.25 so no area is ever excluded automatically.
    (score.max(0.25), reasons)
}

/// Rank candidate repository files by priority using git history and the ledger.
pub fn prioritize(repo: &Path, candidates: &[String]) -> io::Result<Vec<RankedArea>> {
    let ledger = load(repo)?;
    let now = now_unix();
    let mut ranked = Vec::with_capacity(candidates.len());
    for path in candidates {
        let history = ledger.files.get(path);
        let since = history
            .map(|h| h.last_commit.as_str())
            .filter(|c| !c.is_empty());
        let recent_commits = count_recent_commits(repo, path, since);
        let dep_changed = since.is_some_and(|c| dependencies_changed_since(repo, c));
        let (score, reasons) = score_candidate(now, recent_commits, dep_changed, history);
        ranked.push(RankedArea {
            path: path.clone(),
            score,
            reasons,
        });
    }
    ranked.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.path.cmp(&b.path))
    });
    Ok(ranked)
}

fn count_recent_commits(repo: &Path, path: &str, since: Option<&str>) -> usize {
    let range;
    let args = if let Some(commit) = since {
        range = format!("{commit}..HEAD");
        vec!["log", "--oneline", "-n", "20", range.as_str(), "--", path]
    } else {
        vec!["log", "--oneline", "-n", "20", "--", path]
    };
    read_git(repo, &args)
        .map(|out| out.lines().filter(|l| !l.trim().is_empty()).count())
        .unwrap_or(0)
}

fn dependencies_changed_since(repo: &Path, commit: &str) -> bool {
    let mut args = vec!["diff", "--name-only", commit, "HEAD", "--"];
    args.extend_from_slice(DEPENDENCY_FILES);
    read_git(repo, &args).is_ok_and(|out| !out.trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_excludes_previously_investigated_files_and_rewards_defect_density() {
        let now = 1_700_000_000;
        let productive = FileHistory {
            last_investigated_at: now - 3 * 86_400,
            last_commit: "abc".into(),
            investigations: 3,
            confirmed_reproductions: 3,
            rejected_findings: 0,
            repair_attempts: 2,
            verified_repairs: 2,
            estimated_cost_usd: Some(0.5),
            recent_statuses: vec!["reproduced".into()],
        };
        let noisy = FileHistory {
            last_investigated_at: now,
            last_commit: "def".into(),
            investigations: 4,
            confirmed_reproductions: 0,
            rejected_findings: 8,
            repair_attempts: 0,
            verified_repairs: 0,
            estimated_cost_usd: None,
            recent_statuses: vec!["rejected".into()],
        };
        let (prod_score, prod_reasons) = score_candidate(now, 2, true, Some(&productive));
        let (noisy_score, _) = score_candidate(now, 0, false, Some(&noisy));
        let (fresh_score, fresh_reasons) = score_candidate(now, 0, false, None);

        assert!(prod_score > fresh_score);
        assert!(fresh_score > noisy_score);
        assert!(noisy_score >= 0.25);
        assert!(prod_reasons.iter().any(|r| r.contains("defect_density")));
        assert!(prod_reasons
            .iter()
            .any(|r| r.contains("dependency_changed")));
        assert!(fresh_reasons.iter().any(|r| r.contains("unexplored")));
    }

    #[test]
    fn ledger_separates_audit_and_repair_events_and_preserves_unknown_cost() {
        let dir = crate::mutation::DetachedCheckoutGuard::new("ledger-test").unwrap();
        let repo = dir.directory().join("repo");
        let ledgers = dir.directory().join("ledgers");
        std::fs::create_dir(&repo).unwrap();
        std::fs::create_dir(&ledgers).unwrap();

        let paths = vec!["src/parser.py".to_owned()];
        record_event_in(
            &ledgers,
            &repo,
            &paths,
            "deadbeef",
            LedgerEvent::Audit {
                status: "reproduced",
            },
            None,
        )
        .unwrap();
        record_event_in(
            &ledgers,
            &repo,
            &paths,
            "cafebabe",
            LedgerEvent::RepairAttempt { verified: false },
            None,
        )
        .unwrap();
        let mid = load_in(&ledgers, &repo).unwrap();
        let mid_entry = mid.files.get("src/parser.py").unwrap();
        assert_eq!(mid_entry.investigations, 1);
        assert_eq!(mid_entry.confirmed_reproductions, 1);
        assert_eq!(mid_entry.repair_attempts, 1);
        assert_eq!(mid_entry.verified_repairs, 0);
        assert_eq!(mid_entry.estimated_cost_usd, None);

        record_event_in(
            &ledgers,
            &repo,
            &paths,
            "cafebabe",
            LedgerEvent::RepairAttempt { verified: true },
            Some(0.25),
        )
        .unwrap();
        let loaded = load_in(&ledgers, &repo).unwrap();
        let entry = loaded.files.get("src/parser.py").unwrap();
        assert_eq!(entry.investigations, 1);
        assert_eq!(entry.confirmed_reproductions, 1);
        assert_eq!(entry.repair_attempts, 2);
        assert_eq!(entry.verified_repairs, 1);
        assert!((entry.estimated_cost_usd.unwrap() - 0.25).abs() < 1e-9);
        assert_eq!(
            entry.recent_statuses,
            vec!["repaired", "repair_incomplete", "reproduced"]
        );
    }
}
